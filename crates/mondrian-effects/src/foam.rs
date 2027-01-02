//! Reproducible film dynamics and ordered rendering from three optional pictures.
use crate::{simulation_clock::CheckpointBank, EffectFrameExtent};
use glam::Vec2;
use mondrian_core::TimelineTime;
use std::hash::{Hash, Hasher};

mod dynamics;
pub(crate) mod history;
mod projection;
mod raster;
pub(crate) use dynamics::{simulate, Checkpoint};
pub use projection::{FoamTiles, FoamUniform};
pub(crate) use raster::apply_controlled;
pub use raster::foam_frame_f32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FoamError {
    #[error("invalid foam image or transform")]
    Sources,
    #[error("foam exceeds the simulation or tile budget")]
    Budget,
    #[error("cannot allocate foam workspace")]
    Allocation,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Controls {
    pub position: Vec2,
    pub scale_producer: bool,
    pub producer_x: f32,
    pub producer_y: f32,
    pub producer_angle: f32,
    pub rate: f32,
    pub size: f32,
    pub variation: f32,
    pub life: f32,
    pub growth: f32,
    pub strength: f32,
    pub speed: f32,
    pub direction: f32,
    pub wind: f32,
    pub wind_angle: f32,
    pub turbulence: f32,
    pub wobble: f32,
    pub repulsion: f32,
    pub bounce: f32,
    pub viscosity: f32,
    pub stickiness: f32,
    pub zoom: f32,
    pub composite_size: f32,
    pub reflection: f32,
    pub reflection_mix: f32,
    pub contrast: f32,
    pub seed: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Blend {
    Over,
    Isolate,
    Add,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Texture {
    Pearl,
    Glass,
    Soap,
    Mist,
    Ice,
    Amber,
    Emerald,
    Sapphire,
    Copper,
    Ink,
    Chalk,
    Neon,
    Opal,
    Smoke,
    Honey,
    Coral,
    Mercury,
    Ring,
    Solid,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Orientation {
    Fixed,
    Random,
    Velocity,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum FlowFit {
    Stretch,
    Center,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Quality {
    Standard,
    Fine,
    Ultra,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Appearance {
    pub blend: Blend,
    pub texture: Texture,
    pub orientation: Orientation,
    pub flow_fit: FlowFit,
    pub quality: Quality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Environment {
    pub origin: TimelineTime,
    pub geometry: Option<crate::EffectProjectGeometry>,
}

impl Environment {
    fn dimensions(self) -> (Vec2, Vec2) {
        let (extent, par) = self.geometry.map_or((Vec2::splat(256.), 1.), |g| {
            (
                Vec2::new(g.width() as f32, g.height() as f32),
                g.pixel_aspect_ratio().to_f64() as f32,
            )
        });
        let scale = Vec2::new(par, 1.) * (256. / extent.y);
        (extent * scale, scale)
    }

    fn display_size(self) -> Vec2 {
        self.geometry.map_or(Vec2::splat(256.), |g| {
            Vec2::new(
                g.width() as f32 * g.pixel_aspect_ratio().to_f64() as f32,
                g.height() as f32,
            )
        })
    }
}

pub(crate) type Cache = CheckpointBank<Environment, Checkpoint>;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Disc {
    center: Vec2,
    radius: f32,
    orientation: Vec2,
    opacity: f32,
}

/// Fully evaluated shape and material. A pending external flow additionally
/// retains its frozen recipe until the owner binds the historical pictures.
#[derive(Debug, Clone, PartialEq)]
pub struct FoamGrade {
    discs: Box<[Disc]>,
    domain: Vec2,
    appearance: Appearance,
    reflection: f32,
    reflection_mix: f32,
    flow_contrast: f32,
    luminance: [f32; 3],
    pub(crate) history: history::FlowHistory,
}

impl FoamGrade {
    pub fn bubble_count(&self) -> usize {
        self.discs.len()
    }
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>() + size_of_val(self.discs.as_ref()) + self.history.retained_bytes()
    }
    pub(crate) fn estimated_cost(&self) -> u32 {
        4 + self.discs.len().isqrt() as u32
    }
    pub(crate) fn hash_state<H: Hasher>(&self, state: &mut H) {
        self.history.hash(state);
        self.appearance.hash(state);
        self.discs.len().hash(state);
        let mut add = |x: f32| if x == 0. { 0u32 } else { x.to_bits() }.hash(state);
        self.domain
            .to_array()
            .into_iter()
            .chain(self.luminance)
            .chain([self.reflection, self.reflection_mix, self.flow_contrast])
            .for_each(&mut add);
        for disc in &self.discs {
            disc.center
                .to_array()
                .into_iter()
                .chain(disc.orientation.to_array())
                .chain([disc.radius, disc.opacity])
                .for_each(&mut add);
        }
    }
}

#[cfg(test)]
mod tests;
