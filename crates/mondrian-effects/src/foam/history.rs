//! Drive bubble velocities from borrowed flow-map samples. The current
//! raster displacement is only the fallback for an unbound history.
use super::{
    dynamics::{Completed, Driver, Simulation},
    projection, Checkpoint, CheckpointBank, Controls, Environment, FlowFit, FoamError, FoamGrade,
};
use crate::{
    picture_sampling::{affine, sample},
    simulation_history::{
        SimulationHistoryError as Error, SimulationHistoryReader, SimulationRevision,
        SimulationSample, SimulationSource,
    },
    AuxiliaryFloatFrame, EffectFrameExtent,
};
use glam::Vec2;
use mondrian_core::TimelineTime;
use std::{
    fmt,
    hash::{Hash, Hasher},
    sync::Arc,
};

impl<E> From<FoamError> for Error<E> {
    fn from(error: FoamError) -> Self {
        match error {
            FoamError::Budget | FoamError::Allocation => Self::Budget,
            FoamError::Sources => Self::Solver(error.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum FlowHistory {
    Procedural,
    Pending(Arc<FlowReplay>),
    Bound(Arc<(SimulationSource, Option<SimulationRevision>)>),
}
impl FlowHistory {
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Procedural => 0,
            Self::Pending(r) => {
                size_of::<FlowReplay>() + r.program.retained_bytes() + size_of::<[usize; 4]>()
            }
            Self::Bound(evidence) => size_of_val(evidence.as_ref()) + size_of::<[usize; 2]>(),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Key {
    environment: Environment,
    consumer: SimulationSource,
    revision: SimulationRevision,
    luma: [u32; 3],
}

/// The procedural fallback has a separate bank, so rendering it cannot
/// publish or evict anything in this driver's transaction.
pub(crate) struct FlowProgram {
    bank: CheckpointBank<Key, Checkpoint>,
    controls: Box<dyn Fn(TimelineTime) -> Result<Controls, String> + Send + Sync>,
    digest: [u8; 32],
    curve_bytes: usize,
}
impl FlowProgram {
    pub(crate) fn new(
        controls: impl Fn(TimelineTime) -> Result<Controls, String> + Send + Sync + 'static,
        digest: [u8; 32],
        curve_bytes: usize,
    ) -> Self {
        Self {
            bank: CheckpointBank::new(2 << 20),
            controls: Box::new(controls),
            digest,
            curve_bytes,
        }
    }
    pub(crate) fn bank_bytes(&self) -> usize {
        self.bank.capacity_bytes() + size_of::<Self>() - size_of_val(&self.bank)
    }
    fn retained_bytes(&self) -> usize {
        self.bank_bytes() + self.curve_bytes
    }
}

pub(crate) struct FlowReplay {
    pub env: Environment,
    pub now: TimelineTime,
    pub program: Arc<FlowProgram>,
}
impl fmt::Debug for FlowReplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlowReplay")
            .field("env", &self.env)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}
impl PartialEq for FlowReplay {
    fn eq(&self, other: &Self) -> bool {
        (self.env, self.now, self.program.digest) == (other.env, other.now, other.program.digest)
    }
}
impl Eq for FlowReplay {}
impl Hash for FlowReplay {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.env, self.now, self.program.digest).hash(state);
    }
}

pub(crate) struct Publication {
    program: Arc<FlowProgram>,
    key: Key,
    completed: Completed,
}
impl Publication {
    pub(crate) fn bytes(&self) -> usize {
        size_of::<Self>() + self.completed.bytes() + size_of::<[usize; 2]>()
    }
    pub(crate) fn publish(self) {
        self.completed.publish(&self.program.bank, self.key);
    }
}

impl FlowReplay {
    pub(crate) fn bind<R: SimulationHistoryReader>(
        &self,
        grade: &FoamGrade,
        source: SimulationSource,
        reader: &mut R,
        available_bytes: usize,
    ) -> Result<(FoamGrade, Option<Publication>), Error<R::Error>> {
        let failed = |error| Error::Source {
            source_key: Box::new(source),
            time: self.now,
            error,
        };
        reader.check().map_err(failed)?;
        let proof = reader.revision(source).map_err(failed)?;
        let key = proof.map(|revision| Key {
            environment: self.env,
            consumer: SimulationSource { now: source.origin, ..source },
            revision,
            luma: grade.luminance.map(f32::to_bits),
        });
        let simulation = Simulation {
            env: self.env,
            now: self.now,
            appearance: grade.appearance,
            luminance: grade.luminance,
        };
        let reserved = simulation.workspace()?
            + size_of::<Publication>()
            + size_of::<(SimulationSource, Option<SimulationRevision>)>()
            + size_of::<[usize; 4]>();
        let available_bytes = available_bytes.checked_sub(reserved).ok_or(Error::Budget)?;
        let mut driver = Advection {
            simulation: &simulation,
            reader,
            source,
            available_bytes,
        };
        let (mut resolved, completed) = simulation.integrate(
            |tick| key.as_ref().and_then(|key| self.program.bank.restore(key, tick)),
            |time| (self.program.controls)(time).map_err(Error::Solver),
            &mut driver,
        )?;
        reader.check().map_err(failed)?;
        // Both tile consumers use this value to gate their inverse warp.
        // Historical movement has already been applied in simulation space.
        resolved.flow_contrast = 0.;
        resolved.history = FlowHistory::Bound(Arc::new((source, proof)));
        let snapshot = key.zip(completed).map(|(key, completed)| Publication {
            program: self.program.clone(),
            key,
            completed,
        });
        Ok((resolved, snapshot))
    }
}

struct Advection<'a, R> {
    simulation: &'a Simulation,
    reader: &'a mut R,
    source: SimulationSource,
    available_bytes: usize,
}

impl<R: SimulationHistoryReader> Driver<Error<R::Error>> for Advection<'_, R> {
    fn field(
        &mut self,
        time: TimelineTime,
        c: &Controls,
    ) -> Result<Option<Field<'_>>, Error<R::Error>> {
        let source = self.source;
        self.reader.check().map_err(|error| Error::Source {
            source_key: Box::new(source),
            time,
            error,
        })?;
        if c.contrast == 0. {
            return Ok(None);
        }
        let env = self.simulation.env;
        let (domain, _) = env.dimensions();
        let field_extent = EffectFrameExtent::new(domain.x.round().max(1.) as u32, domain.y as u32);
        let frame = SimulationSample {
            source,
            time,
            field_extent,
            available_bytes: self.available_bytes,
        }
        .read(self.reader)?;
        let invalid = || Error::Picture { source_key: Box::new(source), time };
        let fit = match self.simulation.appearance.flow_fit {
            FlowFit::Stretch => Vec2::ONE,
            FlowFit::Center => {
                let extent = frame.frame.extent();
                let source_size = Vec2::new(extent.width() as f32, extent.height() as f32)
                    * projection::step(frame.frame.sampling()).map_err(|_| invalid())?;
                env.display_size() / source_size
            }
        };
        // Central differences span one reference unit on each side. Proxy
        // dimensions cannot alter trajectories or checkpoint identity.
        let step = fit / domain;
        if !step.is_finite() || frame.transform.into_iter().any(|v| v.abs() > 1e8) {
            return Err(invalid());
        }
        Ok(Some(Field {
            frame,
            step,
            zoom: c.zoom,
            luminance: self.simulation.luminance,
            contrast: c.contrast,
        }))
    }
}

pub(super) struct Field<'a> {
    frame: AuxiliaryFloatFrame<'a>,
    step: Vec2,
    zoom: f32,
    luminance: [f32; 3],
    contrast: f32,
}
impl Field<'_> {
    pub(super) fn acceleration(&self, position: Vec2) -> Vec2 {
        let uv = position * self.zoom * self.step + Vec2::splat(0.5);
        // Two wind units at full contrast, in the integrator's frame units.
        0.18 * gradient(self.frame, uv, self.step, self.luminance, self.contrast)
    }
}

/// Same associated-luma operator as the unbound inverse-warp path.
pub(super) fn gradient(
    src: AuxiliaryFloatFrame<'_>,
    center: Vec2,
    step: Vec2,
    l: [f32; 3],
    contrast: f32,
) -> Vec2 {
    let light = |uv| {
        let px = sample(src.frame, affine(src.transform, uv), true);
        (px.x * l[0] + px.y * l[1]) + px.z * l[2]
    };
    let dx = Vec2::new(step.x, 0.);
    let dy = Vec2::new(0., step.y);
    let gradient = Vec2::new(
        light(center + dx) - light(center - dx),
        light(center + dy) - light(center - dy),
    );
    (gradient * contrast).clamp(-Vec2::ONE, Vec2::ONE)
}

#[cfg(test)]
mod tests;
