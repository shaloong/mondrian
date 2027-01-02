//! Linear-light water optics with a conservative four-cell photon splat.

use crate::{AuxiliaryFloatFrame, EffectFloatFrameError, EffectFloatFrameView, EffectFrameExtent};
use std::hash::{Hash, Hasher};

mod controls;
mod raster;
#[cfg(test)]
mod tests;
pub use controls::{CausticsControls, CausticsRaster};

/// Stable input order shared by authored graphs and both render backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum CausticsSource {
    /// Refracted image, defaulting to the primary input.
    Bottom,
    /// Luminance height field. Unbound means flat.
    WaterSurface,
    /// Optional reflected image.
    Sky,
}
impl CausticsSource {
    /// All roles in graph slot order.
    pub const ALL: [Self; 3] = [Self::Bottom, Self::WaterSurface, Self::Sky];
    /// Stable authoring key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Bottom => "bottom",
            Self::WaterSurface => "water_surface",
            Self::Sky => "sky",
        }
    }
}

/// Boundary behavior outside a source raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Repeat {
    /// Once.
    Once = 1,
    /// Tile.
    Tile = 2,
    /// Mirror.
    Mirror = 3,
}

/// Alignment when source and output grids differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Fit {
    /// Center.
    Center = 1,
    /// Stretch to Fit.
    Stretch = 2,
}

/// Light direction model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Light {
    /// Point.
    Point = 1,
    /// Distant.
    Distant = 2,
    /// Overhead.
    Overhead = 3,
    /// First active light in the owning sequence, including ambient and dark samples.
    FirstSequence = 4,
}

/// Material, projection and illumination controls. Inputs are graph edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CausticsParameters {
    /// Linear luminance coefficients follow the working space of the graph.
    pub working_space: mondrian_core::WorkingColorSpace,
    /// Bottom Scale.
    pub bottom_scale: f32,
    /// Bottom Repeat.
    pub bottom_repeat: Repeat,
    /// Bottom Fit.
    pub bottom_fit: Fit,
    /// Bottom Blur.
    pub blur: f32,
    /// Wave Height.
    pub wave_height: f32,
    /// Smoothing.
    pub smoothing: f32,
    /// Water Depth.
    pub water_depth: f32,
    /// Refractive Index.
    pub refractive_index: f32,
    /// Surface Color.
    pub surface_color: [f32; 4],
    /// Surface Opacity.
    pub surface_opacity: f32,
    /// Caustics Strength.
    pub caustics_strength: f32,
    /// Sky Scale.
    pub sky_scale: f32,
    /// Sky Repeat.
    pub sky_repeat: Repeat,
    /// Sky Fit.
    pub sky_fit: Fit,
    /// Sky Intensity.
    pub sky_intensity: f32,
    /// Sky Convergence.
    pub sky_convergence: f32,
    /// Light Type.
    pub light_type: Light,
    /// Light Intensity.
    pub light_intensity: f32,
    /// Light Color.
    pub light_color: [f32; 4],
    /// Light Position.
    pub light_position: [f32; 2],
    /// Light Height.
    pub light_height: f32,
    /// Ambient Light.
    pub ambient: f32,
    /// Diffuse.
    pub diffuse: f32,
    /// Specular.
    pub specular: f32,
    /// Highlight Sharpness.
    pub highlight_sharpness: f32,
}

impl Default for CausticsParameters {
    fn default() -> Self {
        Self {
            working_space: mondrian_core::WorkingColorSpace::LinearRec709,
            bottom_scale: 1.0,
            bottom_repeat: Repeat::Mirror,
            bottom_fit: Fit::Center,
            blur: 0.0,
            wave_height: 0.2,
            smoothing: 5.0,
            water_depth: 0.09999,
            refractive_index: 1.2,
            surface_color: [0., 0.5, 1., 1.],
            surface_opacity: 0.3,
            caustics_strength: 0.0,
            sky_scale: 1.0,
            sky_repeat: Repeat::Mirror,
            sky_fit: Fit::Center,
            sky_intensity: 0.3,
            sky_convergence: 0.2,
            light_type: Light::Distant,
            light_intensity: 1.0,
            light_color: [1.; 4],
            light_position: [128.; 2],
            light_height: 1.0,
            ambient: 0.25,
            diffuse: 0.75,
            specular: 0.09999,
            highlight_sharpness: 10.0,
        }
    }
}

/// The validated, immutable controls for one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct CausticsGrade {
    parameters: CausticsParameters,
    lighting: Lighting,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Lighting {
    Local,
    Pending,
    Empty,
    First {
        light: crate::SceneLight,
        projection: Option<crate::SceneProjection>,
    },
}

/// Authored controls or the requested physical projection were inadmissible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CausticsError {
    /// Nonfinite or outside the authored domain.
    #[error("invalid caustics parameter: {0}")]
    Parameter(&'static str),
    /// A graph must supply exactly three optional bindings.
    #[error("expected bottom, water surface and sky slots")]
    Sources,
    /// A source transform or sample footprint cannot be represented.
    #[error("invalid caustics projection geometry")]
    Geometry,
    /// The owning sequence has not supplied its lights for this sample.
    #[error("caustics needs frozen sequence lights")]
    MissingSceneLights,
    /// A directional or positional light needs the current physical layer transform.
    #[error("caustics needs a valid sequence projection")]
    MissingProjection,
    /// The maximum accumulation or raster footprint would be exceeded.
    #[error("caustics projection exceeds the photon or raster budget")]
    Budget,
}

impl CausticsParameters {
    pub(crate) fn scalars(self) -> [(&'static str, f32, f32, f32); 17] {
        [
            ("bottom_scale", self.bottom_scale, -10.0, 10.0),
            ("blur", self.blur, 0.0, 10.0),
            ("wave_height", self.wave_height, 0.0, 1.0),
            ("smoothing", self.smoothing, 1.0, 50.0),
            ("water_depth", self.water_depth, 0.0, 1.0),
            ("refractive_index", self.refractive_index, 1.0, 2.0),
            ("surface_opacity", self.surface_opacity, 0.0, 1.0),
            ("caustics_strength", self.caustics_strength, 0.0, 5.0),
            ("sky_scale", self.sky_scale, -10.0, 10.0),
            ("sky_intensity", self.sky_intensity, 0.0, 2.0),
            ("sky_convergence", self.sky_convergence, 0.0, 10.0),
            ("light_intensity", self.light_intensity, 0.0, 50.0),
            ("light_height", self.light_height, 0.0009918, 100.0),
            ("ambient", self.ambient, 0.0, 2.0),
            ("diffuse", self.diffuse, 0.0, 2.0),
            ("specular", self.specular, 0.0, 2.0),
            ("highlight_sharpness", self.highlight_sharpness, 0.0, 100.0),
        ]
    }
}

impl CausticsGrade {
    /// Validate the same hard limits used by the inspector.
    pub fn new(p: CausticsParameters) -> Result<Self, CausticsError> {
        for (name, value, min, max) in p.scalars() {
            if !(min..=max).contains(&value) {
                return Err(CausticsError::Parameter(name));
            }
        }
        for (name, color) in [
            ("light_color", p.light_color),
            ("surface_color", p.surface_color),
        ] {
            if !color.iter().all(|c| c.is_finite()) || !(0.0..=1.0).contains(&color[3]) {
                return Err(CausticsError::Parameter(name));
            }
        }
        if !p.light_position.into_iter().all(f32::is_finite) {
            return Err(CausticsError::Parameter("light_position"));
        }
        let lighting = if p.light_type == Light::FirstSequence {
            Lighting::Pending
        } else {
            Lighting::Local
        };
        Ok(Self { parameters: p, lighting })
    }

    /// Get the validated controls.
    pub fn parameters(&self) -> CausticsParameters {
        self.parameters
    }

    /// Whether this occurrence requests its owning sequence's lights.
    pub fn uses_composition_lights(&self) -> bool {
        self.parameters.light_type == Light::FirstSequence
    }

    /// A frozen empty sequence and ambient-only illumination have no direction.
    pub fn requires_projection(&self) -> bool {
        matches!(self.lighting,Lighting::First{light,..} if !light.is_ambient())
    }

    /// Retain exactly one sample. A new frame invalidates the previous projection.
    pub fn with_scene_lighting(&self, scene: std::sync::Arc<crate::SceneLighting>) -> Self {
        let mut bound = self.clone();
        if self.uses_composition_lights() {
            bound.lighting = match scene.first() {
                Some(light) => Lighting::First { light: *light, projection: None },
                None => Lighting::Empty,
            };
        }
        bound
    }

    /// Set the actual source-to-sequence transformation, clearing stale geometry on failure.
    pub fn with_projection(&self, projection: Option<crate::SceneProjection>) -> Self {
        let mut bound = self.clone();
        if let Lighting::First { light, .. } = self.lighting
            && !light.is_ambient()
        {
            bound.lighting = Lighting::First { light, projection };
        }
        bound
    }

    /// Rebase the physical transform after an earlier operation changed the grid.
    pub fn with_stage(&self, stage: crate::EffectRasterBounds) -> Self {
        match self.lighting {
            Lighting::First { projection: Some(projection), .. } => {
                self.with_projection(projection.at_stage(stage))
            }
            _ => self.clone(),
        }
    }

    /// The same admission test applies before planning, recording and CPU rendering.
    pub fn validate_lighting(&self) -> Result<(), CausticsError> {
        match self.lighting {
            Lighting::Pending => Err(CausticsError::MissingSceneLights),
            Lighting::First { light, projection: None } if !light.is_ambient() => {
                Err(CausticsError::MissingProjection)
            }
            _ => Ok(()),
        }
    }

    /// Canonical frame identity. Signed zero has one representation.
    pub fn hash_state<H: Hasher>(&self, state: &mut H) {
        let p = &self.parameters;
        for value in p
            .scalars()
            .into_iter()
            .map(|(_, v, _, _)| v)
            .chain(p.surface_color)
            .chain(p.light_color)
            .chain(p.light_position)
        {
            if value == 0. { 0u32 } else { value.to_bits() }.hash(state);
        }
        p.bottom_repeat.hash(state);
        p.bottom_fit.hash(state);
        p.sky_repeat.hash(state);
        p.sky_fit.hash(state);
        p.light_type.hash(state);
        p.working_space.hash(state);
        match self.lighting {
            Lighting::Local => {}
            Lighting::Pending => 0u8.hash(state),
            Lighting::Empty => 1u8.hash(state),
            Lighting::First { light, projection } => {
                2u8.hash(state);
                light.is_ambient().hash(state);
                let bits = |v: f32| if v == 0. { 0u32 } else { v.to_bits() };
                light.packed().map(bits).hash(state);
                projection.map(|geometry| geometry.affine().map(bits)).hash(state);
            }
        }
    }

    /// Relative shading, reconstruction and transport cost per output pixel.
    /// Role availability is refined by the bound device plan.
    pub fn estimated_cost(&self) -> u32 {
        let p = &self.parameters;
        let smoothing = if self.has_surface(true) {
            5 + (p.smoothing / 16.).ceil() as u32
        } else {
            0
        };
        6 + smoothing
            + u32::from(self.uses_composition_lights()) * 5
            + u32::from(self.projects_light(true)) * 8
            + u32::from(p.blur > 0.) * 8
            + u32::from(p.sky_intensity > 0.)
            + u32::from(p.specular > 0.) * 2
    }

    /// Upper bound excluding inputs and the returned image. The horizontal
    /// pass and photon accumulator occupy the same allocation.
    pub fn scratch_bytes(&self, extent: EffectFrameExtent) -> Option<usize> {
        let count = raster_len(extent).ok()?;
        count.checked_mul(if self.parameters.wave_height > 0. {
            8
        } else {
            0
        })
    }
}

fn raster_len(extent: EffectFrameExtent) -> Result<usize, CausticsError> {
    let count = u64::from(extent.width()) * u64::from(extent.height());
    if count == 0 {
        return Err(CausticsError::Geometry);
    }
    if count > 1 << 25 || extent.width().max(extent.height()) > 65535 {
        return Err(CausticsError::Budget);
    }
    Ok(count as usize)
}

/// Render the full primary grid with fixed bottom, water and sky roles.
pub fn caustics_frame_f32(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &CausticsGrade,
) -> Result<Vec<[f32; 4]>, crate::EffectFloatExecutionError> {
    primary.validate()?;
    for source in sources.iter().flatten() {
        source.frame.validate()?;
    }
    apply_caustics_controlled(primary, sources, grade, &mut || Ok(()))
}

pub(crate) fn apply_caustics_controlled<E: From<CausticsError> + From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    sources: &[Option<AuxiliaryFloatFrame<'_>>],
    grade: &CausticsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    raster::render(primary, sources, grade, checkpoint)
}
