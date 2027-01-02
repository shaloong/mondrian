//! Persistent fracture topology and deterministic, clip-relative impact
//! samples. The scene and bank layout are identical on both executors.
use crate::{
    card_field::{CardCamera, CardLighting, CardProjection},
    surface_scene as scene, AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView,
    EffectFrameExtent,
};
use glam::{Vec2, Vec3, Vec4};
use mondrian_core::ImageSampling;
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

mod controls;
pub(crate) mod history;
mod raster;
mod solids;
#[cfg(test)]
mod tests;
mod topology;

pub use controls::ShatterControls;
pub use solids::{BODY_BYTES, GROUP_BYTES};
pub use topology::{Partition, Pattern};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum ShatterSource {
    Custom,
    Gradient,
    Front,
    Side,
    Back,
}
impl ShatterSource {
    pub const ALL: [Self; 5] = [
        Self::Custom,
        Self::Gradient,
        Self::Front,
        Self::Side,
        Self::Back,
    ];
    pub const fn key(self) -> &'static str {
        match self {
            Self::Custom => "custom_map",
            Self::Gradient => "gradient_layer",
            Self::Front => "front_layer",
            Self::Side => "side_layer",
            Self::Back => "back_layer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum RenderMode {
    All,
    Fixed,
    Detached,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Surface {
    Original,
    Layer,
    Solid,
    TintedOriginal,
    TintedLayer,
    Hidden,
}
impl Surface {
    pub fn uses_layer(self) -> bool {
        matches!(self, Self::Layer | Self::TintedLayer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Tumble {
    Random,
    X,
    Y,
    Z,
    Xy,
    Xz,
    Yz,
    Tangential,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShatterSettings {
    pub render: RenderMode,
    pub fixed_white: bool,
    pub extrusion: f32,
    pub rotation_speed: f32,
    pub tumble: Tumble,
    pub jitter: f32,
    pub viscosity: f32,
    pub mass_variance: f32,
    pub gravity: f32,
    pub direction: f32,
    pub inclination: f32,
    pub tint: [f32; 4],
    pub opacity: f32,
    pub surfaces: [Surface; 3],
    pub camera: CardCamera,
    pub lighting: CardLighting,
    pub luminance: [f32; 3],
}

impl Default for ShatterSettings {
    fn default() -> Self {
        Self {
            render: RenderMode::All,
            fixed_white: false,
            extrusion: 0.2,
            rotation_speed: 0.2,
            tumble: Tumble::Random,
            jitter: 0.09999,
            viscosity: 0.09999,
            mass_variance: 30.,
            gravity: 3.,
            direction: 180.,
            inclination: 0.,
            tint: [1.; 4],
            opacity: 1.,
            surfaces: [Surface::Original, Surface::Solid, Surface::Original],
            camera: Default::default(),
            lighting: Default::default(),
            luminance: mondrian_core::WorkingColorSpace::LinearRec709.luminance_coefficients(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Force {
    pub center: [f32; 2],
    pub depth: f32,
    pub radius: f32,
    pub strength: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impact {
    /// Seconds since this authored field sample.
    pub age: f64,
    pub forces: [Force; 2],
    pub threshold: f32,
    pub inverted: bool,
}

impl Default for Impact {
    fn default() -> Self {
        let first = Force {
            center: [128.; 2],
            depth: 0.09999,
            radius: 0.4,
            strength: 5.,
        };
        Self {
            age: 0.,
            forces: [first, Force { center: [192., 128.], radius: 0., ..first }],
            threshold: 0.,
            inverted: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ShatterError {
    #[error("invalid fracture pattern or dynamics")]
    Parameter,
    #[error("invalid fracture camera or lighting")]
    Scene,
    #[error("invalid fracture source or missing layer")]
    Sources,
    #[error("fracture topology or impact history exceeds the work budget")]
    Budget,
}

type Event = [[f32; 4]; 4];
pub const MAX_EVENTS: usize = 16_384;

#[derive(Debug, Clone, PartialEq)]
pub struct ShatterGrade {
    partition: Partition,
    settings: ShatterSettings,
    events: Vec<Event>,
    pub(crate) fracture: history::FractureHistory,
}

impl ShatterGrade {
    pub fn new(
        partition: Partition,
        settings: ShatterSettings,
        impacts: &[Impact],
    ) -> Result<Self, ShatterError> {
        let s = settings;
        if !(0.0..=10.).contains(&s.extrusion)
            || ![s.rotation_speed, s.jitter, s.viscosity, s.opacity]
                .iter()
                .all(|v| (0.0..=1.).contains(v))
            || !(0.0..=100.).contains(&s.mass_variance)
            || !(0.0..=100.).contains(&s.gravity)
            || !(-90.0..=90.).contains(&s.inclination)
            || !s.direction.is_finite()
            || !s.tint.into_iter().all(f32::is_finite)
            || impacts.is_empty()
        {
            return Err(ShatterError::Parameter);
        }
        if !scene::valid_scene(s.camera, s.lighting, s.luminance) {
            return Err(ShatterError::Scene);
        }
        if impacts.len() > MAX_EVENTS || partition.len() as usize * impacts.len() > 1 << 26 {
            return Err(ShatterError::Budget);
        }
        let mut previous = f64::INFINITY;
        let mut events = Vec::new();
        events.try_reserve_exact(impacts.len()).map_err(|_| ShatterError::Budget)?;
        for event in impacts {
            if !(0.0..=100.).contains(&event.threshold)
                || !(0.0..=31_536_000.).contains(&event.age)
                || event.age > previous
            {
                return Err(ShatterError::Parameter);
            }
            previous = event.age;
            let [a, b] = event.forces;
            let mut packet = [[0.; 4]; 4];
            for (row, f) in packet.iter_mut().zip(event.forces) {
                if !f.center.into_iter().all(f32::is_finite)
                    || !(-10.0..=10.).contains(&f.depth)
                    || !(0.0..=5.).contains(&f.radius)
                    || !(-50.0..=50.).contains(&f.strength)
                {
                    return Err(ShatterError::Parameter);
                }
                *row = [f.center[0] / 256., f.center[1] / 256., f.depth, f.radius];
            }
            packet[2] = [
                a.strength,
                b.strength,
                event.threshold / 100.,
                u8::from(event.inverted) as f32,
            ];
            // Integral of velocity under linear drag, evaluated once per
            // event. Its small-argument limit recovers ordinary free fall.
            let drag = f64::from(s.viscosity) * 4.;
            let t = event.age;
            let x = drag * t;
            let (travel, fall) = if x < 1e-4 {
                (
                    t * (1. - x / 2. + x * x / 6.),
                    t * t * (0.5 - x / 6. + x * x / 24.),
                )
            } else {
                let travel = -(-x).exp_m1() / drag;
                (travel, (t - travel) / drag)
            };
            packet[3] = [travel as f32, fall as f32, 0., 0.];
            events.push(packet);
        }
        Ok(Self {
            partition,
            settings,
            events,
            fracture: history::FractureHistory::Current,
        })
    }

    pub fn settings(&self) -> &ShatterSettings {
        &self.settings
    }
    pub fn tiles(&self) -> &[[[f32; 4]; 5]] {
        self.partition.cells.as_slice()
    }
    pub fn history(&self) -> &[[[f32; 4]; 4]] {
        &self.events
    }
    /// Per-cell immutable first release, present only after the host has
    /// supplied history. Replaces the event scan on both executors.
    pub fn frozen_releases(&self) -> Option<&[[[f32; 4]; 4]]> {
        match &self.fracture {
            history::FractureHistory::Frozen { releases, .. } => Some(releases.as_slice()),
            _ => None,
        }
    }
    /// One shared storage binding holds either authored or resolved events.
    pub fn device_events(&self) -> &[[[f32; 4]; 4]] {
        self.frozen_releases().unwrap_or(&self.events)
    }
    pub fn custom(&self) -> bool {
        self.partition.pattern == Pattern::Custom
    }
    pub fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.partition.retained_bytes()
            + self.events.capacity() * size_of::<Event>()
            + self.fracture.retained_bytes()
    }
    pub fn scratch_bytes(&self, extent: EffectFrameExtent) -> Option<usize> {
        let bins = scene::head_count([extent.width(), extent.height()])? as usize;
        let per = size_of::<solids::Body>()
            + if self.custom() && self.frozen_releases().is_none() {
                size_of::<solids::Group>()
            } else {
                0
            };
        per.checked_mul(self.tiles().len())?.checked_add(bins.checked_mul(4)?)
    }
    pub fn hash_state<H: Hasher>(&self, state: &mut H) {
        let s = self.settings;
        let (c, l) = (s.camera, s.lighting);
        (
            s.render,
            s.fixed_white,
            s.tumble,
            s.surfaces,
            c.projection,
            c.order,
            c.translate_first,
            c.auto_focal,
            l.kind,
            self.events.len(),
        )
            .hash(state);
        self.partition.hash_state(state);
        self.fracture.hash_state(state);
        for v in [
            s.extrusion,
            s.rotation_speed,
            s.jitter,
            s.viscosity,
            s.mass_variance,
            s.gravity,
            s.direction,
            s.inclination,
            s.opacity,
        ]
        .into_iter()
        .chain(s.tint)
        .chain(s.luminance)
        .chain(c.rotation)
        .chain(c.position)
        .chain([c.distance, c.focal_length, c.corner_focal])
        .chain(c.corners.into_iter().flatten())
        .chain(l.position)
        .chain(l.color)
        .chain([
            l.depth,
            l.intensity,
            l.ambient,
            l.diffuse,
            l.specular,
            l.sharpness,
        ])
        .chain(self.events.iter().flatten().flatten().copied())
        {
            if v == 0. { 0u32 } else { v.to_bits() }.hash(state);
        }
    }
}

pub fn shatter_frame_f32(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &ShatterGrade,
) -> Result<Vec<[f32; 4]>, crate::EffectFloatExecutionError> {
    primary.validate()?;
    for source in sources.iter().flatten() {
        source.frame.validate()?
    }
    apply_controlled(primary, sources, grade, &mut || Ok(()))
}

pub(crate) fn apply_controlled<E: From<ShatterError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &ShatterGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let sources: &[_; 5] = sources.try_into().map_err(|_| ShatterError::Sources)?;
    if primary.extent().is_empty() {
        return Ok(Vec::new());
    }
    let controls = grade.controls(
        primary.extent(),
        primary.sampling(),
        sources.map(|s| s.map(|f| f.transform)),
    )?;
    raster::render(primary, *sources, grade, controls, checkpoint)
}
