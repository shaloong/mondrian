//! Replay frozen controls against exact host pictures. Only the final height
//! field crosses the device ABI. Checkpoints never retain picture handles.
use super::{
    solve::{Basin, CompletedSurface, Forces, SurfaceKey, SurfaceModel},
    WaveError, WaveWorldGrade,
};
use crate::{
    auxiliary::sample_auxiliary_associated_f32,
    simulation_history::{
        SimulationHistoryError, SimulationHistoryReader, SimulationRevision, SimulationSample,
        SimulationSource,
    },
    AuxiliaryFloatFrame, AuxiliarySampling, EffectColorDomain, EffectFrameExtent,
};
use mondrian_core::TimelineTime;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

impl<E> From<WaveError> for SimulationHistoryError<E> {
    fn from(value: WaveError) -> Self {
        match value {
            WaveError::Budget => Self::Budget,
            other => Self::Solver(other.to_string()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum TerrainHistory {
    Procedural,
    Pending(Arc<TerrainReplay>),
    Bound(Arc<(SimulationSource, Option<SimulationRevision>)>),
}

impl TerrainHistory {
    pub(super) fn retained_bytes(&self) -> usize {
        match self {
            Self::Pending(replay) => size_of::<TerrainReplay>() + replay.retained_bytes,
            Self::Bound(evidence) => size_of_val(evidence.as_ref()) + size_of::<[usize; 2]>(),
            Self::Procedural => 0,
        }
    }
}

pub(crate) struct TerrainReplay {
    pub basin: Basin,
    pub now: TimelineTime,
    pub model: Arc<SurfaceModel>,
    pub controls: Arc<dyn Fn(TimelineTime) -> Result<TerrainStep, WaveError> + Send + Sync>,
    pub control_digest: [u8; 32],
    pub retained_bytes: usize,
}

// The replay object is an immutable recipe, even though its backing model
// memoizes earlier steps. Equality never observes pointers or cache order.
impl PartialEq for TerrainReplay {
    fn eq(&self, other: &Self) -> bool {
        (self.basin, self.now, self.control_digest)
            == (other.basin, other.now, other.control_digest)
    }
}
impl Eq for TerrainReplay {}
impl Hash for TerrainReplay {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.basin, self.now, self.control_digest).hash(state);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct TerrainStep {
    pub forces: Forces,
    pub steepness: f32,
    pub height: f32,
    pub strength: f32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TerrainRevision {
    consumer: SimulationSource,
    proof: SimulationRevision,
    luma: [u32; 3],
}

pub(crate) struct Publication {
    model: Arc<SurfaceModel>,
    surface: CompletedSurface,
}
impl Publication {
    pub(crate) fn publish(self) {
        self.surface.publish(&self.model);
    }
}

impl TerrainStep {
    fn openness(
        self,
        field: &mut [f32],
        n: usize,
        luma: [f32; 3],
        frame: AuxiliaryFloatFrame<'_>,
    ) -> Option<bool> {
        let mut obstacle = false;
        for (i, open) in field.iter_mut().enumerate() {
            let uv = [i % n, i / n].map(|v| (v as f32 + 0.5) / n as f32);
            let [r, g, b, _] = sample_auxiliary_associated_f32(
                frame,
                uv,
                AuxiliarySampling::FRAME_TRANSFORM_LINEAR_CLAMP,
            );
            let value = (r * luma[0] + g * luma[1] + b * luma[2]).clamp(0., 1.);
            if !value.is_finite() {
                return None;
            }
            // The portion above the waterline creates a bank. Wave strength
            // also attenuates transmission in shallows below this threshold.
            let bank = (value - self.height).max(0.) / (1. - self.height).max(f32::EPSILON);
            *open = ((1. - self.steepness * bank) * (1. - self.strength * value)).clamp(0., 1.);
            obstacle |= *open < 1.;
        }
        Some(obstacle)
    }
}

impl TerrainReplay {
    // Two state planes, a copy for a partial tick, output and one map.
    pub(crate) fn workspace(&self) -> usize {
        self.snapshot_bytes()
            + 4 * self.field_bytes()
            + size_of::<super::solve::State>()
            + size_of::<WaveWorldGrade>()
            + size_of::<(SimulationSource, Option<SimulationRevision>)>()
            + size_of::<[usize; 4]>()
    }
    pub(crate) fn snapshot_bytes(&self) -> usize {
        2 * self.field_bytes()
            + size_of::<super::solve::State>()
            + size_of::<Publication>()
            + size_of::<[usize; 2]>()
    }
    pub(crate) fn field_bytes(&self) -> usize {
        self.basin.side * self.basin.side * size_of::<f32>()
    }

    pub(crate) fn bind<R: SimulationHistoryReader>(
        &self,
        grade: &WaveWorldGrade,
        source: SimulationSource,
        reader: &mut R,
        available_bytes: usize,
    ) -> Result<(WaveWorldGrade, Option<Publication>), SimulationHistoryError<R::Error>> {
        type Error<E> = SimulationHistoryError<E>;
        let source_error =
            |time, error| Error::Source { source_key: Box::new(source), time, error };
        reader.check().map_err(|e| source_error(self.now, e))?;
        let proof = reader.revision(source).map_err(|e| source_error(self.now, e))?;
        let first = (self.controls)(self.basin.origin)?;
        let [r, g, b, _] = grade.controls[3];
        let luma = [r, g, b];
        let key = SurfaceKey {
            basin: self.basin,
            terrain: proof.map(|proof| TerrainRevision {
                // The same bank is shared by future requests on this exact
                // invocation. Output time belongs to the tick, not its scope.
                consumer: SimulationSource { now: source.origin, ..source },
                proof,
                luma: luma.map(f32::to_bits),
            }),
        };
        let n = self.basin.side;
        let field_extent = EffectFrameExtent::new(n as u32, n as u32);
        let mut field = Vec::new();
        field.try_reserve_exact(n * n).map_err(|_| Error::Budget)?;
        field.resize(n * n, 1.);
        let mut last = None;
        let mut obstacle = false;
        let (heights, surface) = self.model.integrate(
            key,
            self.now,
            first.forces,
            proof.is_some(),
            |state, time| {
                reader.check().map_err(|e| source_error(time, e))?;
                let step = if time == self.basin.origin {
                    first
                } else {
                    (self.controls)(time)?
                };
                if last != Some(time) {
                    let frame = reader
                        .read(SimulationSample { source, time, field_extent, available_bytes })
                        .map_err(|e| source_error(time, e))?;
                    if frame.frame.extent().is_empty()
                        || frame.frame.validate().is_err()
                        || !frame.frame.format().alpha().is_straight_compatible()
                        || frame.frame.format().precision()
                            != crate::EffectWorkingPrecision::Float32
                        || frame.frame.format().domain() != EffectColorDomain::SceneLinearRgb
                        || !frame.transform.into_iter().all(f32::is_finite)
                    {
                        return Err(Error::Picture { source_key: Box::new(source), time });
                    }
                    if size_of_val(frame.frame.pixels()) > available_bytes {
                        return Err(Error::Budget);
                    }
                    obstacle = step
                        .openness(&mut field, n, luma, frame)
                        .ok_or_else(|| Error::Picture { source_key: Box::new(source), time })?;
                    last = Some(time);
                }
                state.advance(n, step.forces, obstacle.then_some(field.as_slice()));
                Ok::<_, Error<R::Error>>(())
            },
        )?;
        reader.check().map_err(|e| source_error(self.now, e))?;
        let grade = WaveWorldGrade {
            heights,
            controls: grade.controls,
            history: TerrainHistory::Bound(Arc::new((source, proof))),
        };
        Ok((
            grade,
            proof.map(|_| Publication { model: self.model.clone(), surface }),
        ))
    }
}
