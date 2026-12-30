//! Physical projection and immutable Sequence lights shared by surface effects.
//! Input colors are already in the owning Sequence's working space.
use crate::EffectRasterBounds;
use mondrian_core::{ImageSampling, SceneLightFalloff, SceneLightSample, SceneLightSource};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

const MAX_LIGHT_COMPONENT: f32 = 65_536.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SceneLightingError {
    #[error("layer projection must be finite and invertible")]
    InvalidProjection,
    #[error("scene light contains invalid geometry or values")]
    InvalidLight,
}

/// One actual source raster's affine map into the owning Sequence's physical
/// pixels. X includes the Sequence pixel aspect and both axes include the
/// output sampling density. The map already includes picture interpretation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneProjection([f32; 6]);

impl SceneProjection {
    /// Bind the layer transform and physical output sampling to the scene projection.
    pub fn from_layer(
        transform: [f32; 6],
        output_sampling: ImageSampling,
    ) -> Result<Self, SceneLightingError> {
        let [sx, sy] = output_sampling.render_scale();
        let factors = [
            output_sampling.sample_aspect_ratio().to_f64() / sx.to_f64(),
            1.0 / sy.to_f64(),
        ];
        let affine =
            std::array::from_fn(|index| (f64::from(transform[index]) * factors[index / 3]) as f32);
        Self::from_physical(affine)
    }

    pub(crate) fn from_physical(affine: [f32; 6]) -> Result<Self, SceneLightingError> {
        let [a, b, _, c, d, _] = affine.map(f64::from);
        let determinant = a * d - b * c;
        if !affine.into_iter().all(f32::is_finite)
            || determinant == 0.0
            || ![d, -c, -b, a]
                .map(|value| (value / determinant) as f32)
                .into_iter()
                .all(f32::is_finite)
        {
            return Err(SceneLightingError::InvalidProjection);
        }
        Ok(Self(affine))
    }

    /// Rebase the layer transform to a concrete stage, preserving half-pixel shifts.
    pub fn at_stage(self, stage: EffectRasterBounds) -> Option<Self> {
        Self::from_physical(stage.project_affine(self.0)).ok()
    }

    /// Row-major 2 x 3 map from raster coordinates to physical pixels.
    pub const fn affine(self) -> [f32; 6] {
        self.0
    }

    /// Inverse transpose used to move gradients into physical space.
    pub fn normal_gradient(self) -> [f32; 4] {
        let [a, b, _, c, d, _] = self.0.map(f64::from);
        let determinant = a * d - b * c;
        [d, -c, -b, a].map(|value| (value / determinant) as f32)
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        self.0.map(f32::to_bits).hash(state);
    }
}

/// A single evaluated sample, before aggregation or culling. The packed
/// layout matches the direct-light ABI. Ambient uses the color lanes only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneLight {
    packed: [f32; 16],
    ambient: bool,
}

impl SceneLight {
    pub const fn packed(&self) -> &[f32; 16] {
        &self.packed
    }

    pub const fn is_ambient(&self) -> bool {
        self.ambient
    }
}

/// Packed, immutable render lighting in the order supplied by the Sequence.
/// Each light is four vec4s shared by the CPU kernel and the GPU storage ABI.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneLighting {
    first: Option<SceneLight>,
    pub(crate) lights: Arc<[[f32; 16]]>,
    pub(crate) ambient: [f32; 3],
}

impl SceneLighting {
    /// Prepare scene lighting from samples evaluated at the same sequence time.
    pub fn freeze(samples: &[SceneLightSample]) -> Result<Self, SceneLightingError> {
        let mut first = None;
        let mut lights = Vec::new();
        let mut ambient = [0.0; 3];
        for sample in samples {
            if !sample.color.into_iter().all(f32::is_finite)
                || !sample.intensity_percent.is_finite()
            {
                return Err(SceneLightingError::InvalidLight);
            }
            let power = sample.intensity_percent * 0.01;
            let color = sample.color.map(|value| bounded_light(value * power));
            let pack = match sample.source {
                SceneLightSource::Ambient => {
                    if first.is_none() {
                        let mut packed = [0.0; 16];
                        packed[..3].copy_from_slice(&color);
                        first = Some(SceneLight { packed, ambient: true });
                    }
                    for (value, component) in ambient.iter_mut().zip(color) {
                        *value = bounded_light(*value + component);
                    }
                    continue;
                }
                SceneLightSource::Parallel { position, target, falloff } => {
                    pack_light(color, position, Some(target), None, falloff)?
                }
                SceneLightSource::Point { position, falloff } => {
                    pack_light(color, position, None, None, falloff)?
                }
                SceneLightSource::Spot {
                    position,
                    target,
                    cone_angle_degrees,
                    cone_feather_percent,
                    falloff,
                } => pack_light(
                    color,
                    position,
                    Some(target),
                    Some([cone_angle_degrees, cone_feather_percent]),
                    falloff,
                )?,
            };
            if first.is_none() {
                first = Some(SceneLight { packed: pack, ambient: false });
            }
            if color != [0.0; 3] {
                lights.push(pack);
            }
        }
        Ok(Self { first, lights: lights.into(), ambient })
    }

    /// First active source in authored order, including black or ambient
    /// lights. A zero-intensity animation key never selects a different lamp.
    pub const fn first(&self) -> Option<&SceneLight> {
        self.first.as_ref()
    }

    /// Whether the aggregate contributes any prepared lights.
    pub fn is_empty(&self) -> bool {
        self.lights.is_empty() && self.ambient == [0.0; 3]
    }

    // Glass consumes only this aggregate. Keep its pixel identity and
    // cache bytes independent of first-light consumers.
    pub(crate) fn hash_state(&self, state: &mut impl Hasher) {
        self.ambient.map(f32::to_bits).hash(state);
        self.lights.len().hash(state);
        for light in self.lights.iter() {
            light.map(f32::to_bits).hash(state);
        }
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(std::mem::size_of_val(&*self.lights))
    }

    /// Number of directional or positional lights, excluding the ambient sum.
    pub fn light_count(&self) -> usize {
        self.lights.len()
    }
}

pub(crate) fn bounded_light(value: f32) -> f32 {
    value.clamp(-MAX_LIGHT_COMPONENT, MAX_LIGHT_COMPONENT)
}

pub(crate) fn pack_light(
    color: [f32; 3],
    position: [f32; 3],
    target: Option<[f32; 3]>,
    cone: Option<[f32; 2]>,
    falloff: SceneLightFalloff,
) -> Result<[f32; 16], SceneLightingError> {
    if !position.into_iter().all(f32::is_finite) {
        return Err(SceneLightingError::InvalidLight);
    }
    let direction = if let Some(target) = target {
        let delta: [f64; 3] =
            std::array::from_fn(|axis| f64::from(target[axis]) - f64::from(position[axis]));
        let length = delta.into_iter().map(|x| x * x).sum::<f64>().sqrt();
        if !length.is_finite() || length == 0.0 {
            return Err(SceneLightingError::InvalidLight);
        }
        delta.map(|x| (x / length) as f32)
    } else {
        [0.0; 3]
    };
    let [inner, outer] = if let Some([angle, feather]) = cone {
        if !(0.0..=180.0).contains(&angle) || !(0.0..=100.0).contains(&feather) {
            return Err(SceneLightingError::InvalidLight);
        }
        let outer = angle.to_radians() * 0.5;
        [(outer * (1.0 - 0.01 * feather)).cos(), outer.cos()]
    } else {
        [0.0; 2]
    };
    let (falloff_kind, radius, range) = match falloff {
        SceneLightFalloff::None => (0.0, 0.0, 0.0),
        SceneLightFalloff::Smooth { radius, distance } => (1.0, radius, distance),
        SceneLightFalloff::InverseSquareClamped { radius } => (2.0, radius, 0.0),
    };
    if ![radius, range].into_iter().all(|value| value.is_finite() && value >= 0.0) {
        return Err(SceneLightingError::InvalidLight);
    }
    let kind = if cone.is_some() {
        2.0
    } else {
        f32::from(target.is_none())
    };
    Ok([
        color[0],
        color[1],
        color[2],
        kind,
        position[0],
        position[1],
        position[2],
        falloff_kind,
        direction[0],
        direction[1],
        direction[2],
        radius,
        range,
        inner,
        outer,
        0.0,
    ])
}

pub(crate) fn unit(vector: [f32; 3]) -> ([f32; 3], f32) {
    let scale = vector[0].abs().max(vector[1].abs()).max(vector[2].abs());
    if !scale.is_finite() || scale == 0.0 {
        return ([0.0; 3], 0.0);
    }
    let reduced = vector.map(|value| value / scale);
    let length = dot(reduced, reduced).sqrt();
    (reduced.map(|value| value / length), length * scale)
}

pub(crate) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] * b[0] + a[1] * b[1]) + a[2] * b[2]
}

/// Incident direction and attenuation for one non-ambient light in physical space.
pub(crate) fn scene_incident(light: &[f32; 16], position: [f32; 3]) -> ([f32; 3], f32) {
    let (direction, distance) = if light[3] == 0.0 && light[7] == 0.0 {
        ([0.0; 3], 0.0)
    } else {
        unit(std::array::from_fn(|i| light[i + 4] - position[i]))
    };
    let to_light = if light[3] == 0.0 {
        [-light[8], -light[9], -light[10]]
    } else {
        direction
    };
    let outside = (distance - light[11]).max(0.0);
    let mut falloff = if light[7] == 1.0 && outside > 0.0 {
        if light[12] == 0.0 {
            0.0
        } else {
            (1.0 - outside / light[12]).max(0.0)
        }
    } else if light[7] == 2.0 && outside > 0.0 {
        let ratio = light[11] / distance;
        ratio * ratio
    } else {
        1.0
    };
    if light[3] == 2.0 {
        let angle = dot(to_light.map(|x| -x), [light[8], light[9], light[10]]);
        let cone = if light[13] > light[14] {
            ((angle - light[14]) / (light[13] - light[14])).clamp(0.0, 1.0)
        } else {
            f32::from(angle >= light[14])
        };
        falloff *= cone;
    }
    (to_light, falloff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EffectFrameExtent;
    use std::collections::hash_map::DefaultHasher;

    #[test]
    fn first_scene_light_precedes_glass_aggregation_and_energy_culling() {
        let ambient = SceneLightSample { color: [0.0, 0.5, 1.0], ..Default::default() };
        let zero = SceneLightSample {
            intensity_percent: 0.0,
            source: SceneLightSource::Point {
                position: [1.0, 2.0, 3.0],
                falloff: SceneLightFalloff::None,
            },
            ..Default::default()
        };
        let point = SceneLightSample { intensity_percent: 50.0, ..zero };
        let hash = |scene: &SceneLighting| {
            let mut state = DefaultHasher::new();
            scene.hash_state(&mut state);
            state.finish()
        };
        let first = SceneLighting::freeze(&[zero, ambient, point, ambient]).unwrap();
        let other = SceneLighting::freeze(&[ambient, point, ambient]).unwrap();
        let off = first.first().unwrap();
        assert!(!off.is_ambient());
        assert_eq!(off.packed()[..4], [0., 0., 0., 1.]);
        assert_eq!(off.packed()[4..7], [1., 2., 3.]);
        let sky = other.first().unwrap();
        assert!(sky.is_ambient());
        assert_eq!(sky.packed()[..3], ambient.color);
        assert_eq!(first.ambient, [0., 1., 2.]);
        assert_eq!(first.light_count(), 1);
        assert_eq!(first.lights, other.lights);
        assert_eq!(hash(&first), hash(&other));
        assert!(SceneLighting::freeze(&[]).unwrap().first().is_none());
    }

    #[test]
    fn scene_projection_applies_half_pixel_stage_translation_in_physical_space_once() {
        let projection =
            SceneProjection::from_layer([2., 1., 6., 0., -4., 9.], ImageSampling::UNIT_SQUARE)
                .unwrap();
        let stage = EffectRasterBounds::centered_on(
            EffectFrameExtent::new(3, 2),
            EffectFrameExtent::new(4, 5),
        )
        .unwrap();
        let rebased = projection.at_stage(stage).unwrap();
        assert_eq!(rebased.affine(), [2., 1., 3.5, 0., -4., 15.]);
        assert_eq!(rebased.normal_gradient(), projection.normal_gradient());
    }
}
