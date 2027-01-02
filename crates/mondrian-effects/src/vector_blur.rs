//! Float32 blur along a channel-derived direction field.

use crate::auxiliary::sample_auxiliary_associated_f32;
use crate::channel_combiner::sample_slot;
use crate::glass::{filter_raster_height, height_sample, taps, GlassHeightPlan};
use crate::hsl_space::{extremes, hue_sextant, NEUTRAL_CHROMA};
use crate::{
    AuxiliaryFloatFrame, AuxiliarySampling, ChannelCombinerDerived, ChannelCombinerSlot,
    EffectAlphaConsumer, EffectFloatExecutionError, EffectFloatFrame, EffectFloatFrameError,
    EffectFloatFrameView, EffectFrameExtent, EffectProcessorControl, EffectRasterBounds,
    PIXEL_CENTRE,
};
use glam::Vec2;
use mondrian_core::{ColorFrameAlpha, ImageSampling};
use std::hash::{Hash, Hasher};

/// Maximum number of samples of the source picture in one output pixel.
pub const VECTOR_BLUR_MAX_TAPS: u32 = 31;

/// How a scalar map defines a direction and a blur profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VectorBlurType {
    Natural,
    ConstantLength,
    Perpendicular,
    DirectionCenter,
    DirectionFading,
}

impl VectorBlurType {
    pub const OPTIONS: [(&'static str, &'static str, Self); 5] = [
        ("natural", "自然", Self::Natural),
        ("constant_length", "恒定长度", Self::ConstantLength),
        ("perpendicular", "垂直", Self::Perpendicular),
        ("direction_center", "方向居中", Self::DirectionCenter),
        ("direction_fading", "方向衰减", Self::DirectionFading),
    ];

    const fn uses_direction(self) -> bool {
        matches!(self, Self::DirectionCenter | Self::DirectionFading)
    }

    fn sample(self, index: u32, count: u32) -> (f32, f32) {
        let time = (index as f32 + 0.5) / count as f32;
        match self {
            Self::DirectionFading => (time, 1.0 - time),
            Self::ConstantLength | Self::DirectionCenter => (2.0 * time - 1.0, 1.0),
            Self::Natural | Self::Perpendicular => {
                let along = 2.0 * time - 1.0;
                (along, 1.0 - along.abs())
            }
        }
    }
}

/// Channel interpreted as a scalar height or angle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum VectorBlurProperty {
    Red,
    Green,
    Blue,
    Alpha,
    Luminance,
    Lightness,
    Hue,
    Saturation,
}

impl VectorBlurProperty {
    pub const OPTIONS: [(&'static str, &'static str, Self); 8] = [
        ("red", "红色", Self::Red),
        ("green", "绿色", Self::Green),
        ("blue", "蓝色", Self::Blue),
        ("alpha", "Alpha", Self::Alpha),
        ("luminance", "亮度", Self::Luminance),
        ("lightness", "明度", Self::Lightness),
        ("hue", "色相", Self::Hue),
        ("saturation", "饱和度", Self::Saturation),
    ];

    fn scalar(self, associated: [f32; 4], coefficients: [f32; 3]) -> f32 {
        let [r, g, b, alpha] = associated;
        if self == Self::Alpha || alpha <= 0.0 {
            return alpha.max(0.0);
        }
        let straight = [
            (r / alpha).clamp(0.0, 1.0),
            (g / alpha).clamp(0.0, 1.0),
            (b / alpha).clamp(0.0, 1.0),
            alpha,
        ];
        let slot = match self {
            Self::Red => ChannelCombinerSlot::Channel(0),
            Self::Green => ChannelCombinerSlot::Channel(1),
            Self::Blue => ChannelCombinerSlot::Channel(2),
            Self::Alpha => ChannelCombinerSlot::Channel(3),
            Self::Luminance => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Luminance),
            Self::Lightness => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Lightness),
            Self::Hue => unreachable!("hue requires both chroma components"),
            Self::Saturation => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Saturation),
        };
        alpha * sample_slot(straight, slot, coefficients).clamp(0.0, 1.0)
    }
}

/// Hue is invariant to a shared RGB offset. Retain the two channel differences
/// in associated space through reduction, softening and reconstruction. A grey
/// or transparent tap contributes zero chroma, never an arbitrary red angle.
enum VectorField {
    Scalar(Vec<f32>),
    Chroma(Vec<Vec2>),
}

fn chroma([r, g, b, a]: [f32; 4]) -> Vec2 {
    if a <= 0.0 {
        return Vec2::ZERO;
    }
    let g = g.clamp(0.0, a);
    Vec2::new(r.clamp(0.0, a) - g, b.clamp(0.0, a) - g)
}

impl VectorField {
    fn sample(&self, size: [usize; 2], point: [f32; 2]) -> Option<f32> {
        match self {
            Self::Scalar(plane) => Some(height_sample(plane, size, point)),
            Self::Chroma(plane) => {
                let value = height_sample(plane, size, point);
                let rgb = [value.x, 0.0, value.y];
                let (high, low) = extremes(rgb);
                let span = high - low;
                (span > NEUTRAL_CHROMA).then(|| hue_sextant(rgb, high, span) / 6.0)
            }
        }
    }

    fn difference(&self, size: [usize; 2], plus: [f32; 2], minus: [f32; 2]) -> f32 {
        let (Some(a), Some(b)) = (self.sample(size, plus), self.sample(size, minus)) else {
            return 0.0;
        };
        let delta = a - b;
        match self {
            Self::Scalar(_) => delta,
            // At antipodes the shortest arc has no unique orientation.
            Self::Chroma(_) if (delta.abs() - 0.5).abs() <= 1.0e-6 => 0.0,
            Self::Chroma(_) => delta - delta.round(),
        }
    }
}

/// Validated parameters in physical pixels and author degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VectorBlurGrade {
    kind: VectorBlurType,
    amount: f32,
    angle: f32,
    ridge: f32,
    property: VectorBlurProperty,
    softness: f32,
    coefficients: [f32; 3],
}

/// A Vector Blur control falls outside the native range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VectorBlurError {
    #[error("Vector Blur requires a finite angle and luminance coefficients")]
    NonFinite,
    #[error("Vector Blur amount, ridge smoothness or map softness is out of range")]
    Range,
}

impl VectorBlurGrade {
    /// Author model excluding the visual source address.
    pub fn new(
        kind: VectorBlurType,
        amount: f32,
        angle: f32,
        ridge: f32,
        property: VectorBlurProperty,
        softness: f32,
        coefficients: [f32; 3],
    ) -> Result<Self, VectorBlurError> {
        if !angle.is_finite() || !coefficients.into_iter().all(f32::is_finite) {
            return Err(VectorBlurError::NonFinite);
        }
        if !(-500.0..=500.0).contains(&amount)
            || !(0.0..=100.0).contains(&ridge)
            || !(0.0..=500.0).contains(&softness)
        {
            return Err(VectorBlurError::Range);
        }
        Ok(Self {
            kind,
            amount,
            angle: angle.rem_euclid(360.0),
            ridge,
            property,
            softness,
            coefficients,
        })
    }

    /// Whether the vector displacement has zero magnitude.
    pub const fn is_identity(self) -> bool {
        self.amount == 0.0
    }

    /// Select the two-channel field only for the circular property.
    pub fn uses_chroma_field(self) -> bool {
        self.property == VectorBlurProperty::Hue
    }

    /// Peak CPU field storage. During a filter pass only the input and output
    /// planes coexist. The destination picture is budgeted separately.
    pub(crate) fn scratch_bytes(self, extent: EffectFrameExtent) -> usize {
        let bytes = if self.uses_chroma_field() {
            std::mem::size_of::<Vec2>()
        } else {
            std::mem::size_of::<f32>()
        };
        (extent.width() as usize)
            .saturating_mul(extent.height() as usize)
            .saturating_mul(bytes)
            .saturating_mul(if self.softness > 0.0 { 2 } else { 1 })
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        self.kind.hash(state);
        self.property.hash(state);
        [self.amount, self.angle, self.ridge, self.softness]
            .map(f32::to_bits)
            .hash(state);
        self.coefficients.map(f32::to_bits).hash(state);
    }

    /// Resolve vector sampling distances and direction controls for the current raster.
    pub fn gpu_controls(
        self,
        sampling: ImageSampling,
        extent: EffectFrameExtent,
    ) -> VectorBlurGpuControls {
        let [x, y] = sampling.render_scale().map(|value| value.to_f64() as f32);
        let par = sampling.sample_aspect_ratio().to_f64() as f32;
        let pixels_per_unit = [x / par, y];
        let distance = self.amount.abs() * pixels_per_unit[0].max(pixels_per_unit[1]);
        let mut samples = (distance.ceil() as u32).clamp(3, VECTOR_BLUR_MAX_TAPS);
        if samples.is_multiple_of(2) {
            samples += 1;
        }
        let angle = self.angle.to_radians();
        let (sine, cosine) = angle.sin_cos();
        let weight_sum = (0..samples).map(|i| self.kind.sample(i, samples).1).sum::<f32>();
        VectorBlurGpuControls {
            height: GlassHeightPlan::from_softness(self.softness, extent, sampling),
            pixels_per_unit,
            samples,
            angle,
            sine,
            cosine,
            normalization: weight_sum.recip(),
        }
    }

    /// First eight words of the shared scalar-plane draw payload.
    pub fn uniform_words(
        self,
        controls: VectorBlurGpuControls,
        source: EffectFrameExtent,
        bounds: EffectRasterBounds,
    ) -> [[f32; 4]; 8] {
        let channel = match self.property {
            VectorBlurProperty::Hue => 7,
            VectorBlurProperty::Saturation => 6,
            property => property as u8,
        };
        let [px, py] = controls.pixels_per_unit;
        let [r, g, b] = self.coefficients;
        let [ox, oy] = bounds.origin_half_pixels().map(|value| value as f32 * 0.5);
        [
            [
                f32::from(channel),
                self.amount,
                self.ridge,
                f32::from(self.kind as u8),
            ],
            [
                controls.angle,
                controls.sine,
                controls.cosine,
                controls.samples as f32,
            ],
            [
                controls.height.factor as f32,
                px,
                py,
                controls.normalization,
            ],
            [0.0; 4],
            [0.0; 4],
            [r, g, b, 0.0],
            [0.0; 4],
            [ox, oy, source.width() as f32, source.height() as f32],
        ]
    }

    fn vector(
        self,
        controls: VectorBlurGpuControls,
        field: &VectorField,
        dimensions: [usize; 2],
        index: [f32; 2],
    ) -> [f32; 2] {
        let factor = controls.height.factor as f32;
        let point = index.map(|x| (x + PIXEL_CENTRE) / factor - PIXEL_CENTRE);
        let [px, py] = controls.pixels_per_unit;
        if self.kind.uses_direction() {
            let Some(value) = field.sample(dimensions, point) else {
                return [0.0; 2];
            };
            let direction = |cycles| {
                let angle: f32 = controls.angle + std::f32::consts::TAU * (value * cycles);
                let (sine, cosine) = angle.sin_cos();
                Vec2::new(cosine, sine)
            };
            // Fractional turns of a circular map would put a seam at red.
            // Interpolate adjacent integer windings as displacement vectors.
            let v = if self.uses_chroma_field() && self.ridge.fract() > 0.0 {
                let lower = self.ridge.floor();
                let a = direction(lower);
                a + (direction(lower + 1.0) - a) * self.ridge.fract()
            } else {
                direction(self.ridge)
            };
            return [self.amount * v.x * px, self.amount * v.y * py];
        }

        let [x, y] = point;
        let dx = field.difference(dimensions, [x + 1.0, y], [x - 1.0, y]);
        let dy = field.difference(dimensions, [x, y + 1.0], [x, y - 1.0]);
        // Filtering a constant field can differ by a few Float32 ulps across
        // adjacent texels. Suppress that noise before normalizing the slope.
        if dx.abs().max(dy.abs()) <= 1.0e-6 {
            return [0.0; 2];
        }
        let gradient = [dx * (0.5 * px / factor), dy * (0.5 * py / factor)];
        let scale = gradient[0].abs().max(gradient[1].abs());
        if scale <= 1.0e-8 {
            return [0.0; 2];
        }
        let [gx, gy] = gradient.map(|v| v / scale);
        let unit_length = (gx * gx + gy * gy).sqrt();
        let length = scale * unit_length;
        let [gx, gy] = if self.kind == VectorBlurType::Perpendicular {
            [-gy, gx]
        } else {
            [gx, gy]
        };
        let span = self.amount * (length / (length + 0.005 * self.ridge)) / unit_length;
        [
            span * (gx * controls.cosine - gy * controls.sine) * px,
            span * (gx * controls.sine + gy * controls.cosine) * py,
        ]
    }
}

/// Shared scalar plane extent and Float32 raster controls.
#[derive(Debug, Clone, Copy)]
pub struct VectorBlurGpuControls {
    pub height: GlassHeightPlan,
    pub pixels_per_unit: [f32; 2],
    pub samples: u32,
    pub angle: f32,
    pub sine: f32,
    pub cosine: f32,
    pub normalization: f32,
}

pub(crate) fn execute_vector_blur_node(
    primary: EffectFloatFrame,
    raster_stage: crate::EffectRasterStage,
    auxiliary: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: VectorBlurGrade,
    control: &mut EffectProcessorControl<'_>,
) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
    if primary.is_empty() || grade.is_identity() {
        return Ok(primary);
    }
    let mut checkpoint = || {
        control
            .checkpoint()
            .map_err(|reason| EffectFloatExecutionError::Stopped { reason })
    };
    let mut primary = crate::materialize_finite_coverage_controlled(
        primary,
        EffectAlphaConsumer::StraightCoverageOperation,
        &mut checkpoint,
    )?;
    *primary.allocation_mut() = blur_pixels(
        primary.view(),
        raster_stage,
        auxiliary,
        grade,
        &mut checkpoint,
    )?;
    primary.set_format_after_write(primary.format().with_alpha(ColorFrameAlpha::StraightCoverage));
    primary.view().validate_controlled(&mut checkpoint)?;
    Ok(primary)
}

pub(crate) fn blur_pixels<E: From<EffectFloatFrameError>>(
    primary: EffectFloatFrameView<'_>,
    raster_stage: crate::EffectRasterStage,
    auxiliary: Option<(AuxiliaryFloatFrame<'_>, AuxiliarySampling)>,
    grade: VectorBlurGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<Vec<[f32; 4]>, E> {
    let extent = primary.extent();
    let (source_extent, bounds) = raster_stage.bind(extent)?;
    let [ox, oy] = bounds.origin_half_pixels().map(|value| value as f32 * 0.5);
    let source_size = [source_extent.width() as f32, source_extent.height() as f32];
    let size = [extent.width() as usize, extent.height() as usize];
    let controls = grade.gpu_controls(primary.sampling(), extent);
    let sample = |index: usize| {
        if let Some((raster, sampling)) = auxiliary {
            let uv = [
                ((index % size[0]) as f32 + PIXEL_CENTRE + ox) / source_size[0],
                ((index / size[0]) as f32 + PIXEL_CENTRE + oy) / source_size[1],
            ];
            sample_auxiliary_associated_f32(raster, uv, sampling)
        } else {
            let [r, g, b, a] = primary.pixels()[index];
            [r * a, g * a, b * a, a]
        }
    };
    let (field, dimensions) = if grade.uses_chroma_field() {
        let (plane, size) = build_field(size, controls.height, |i| chroma(sample(i)), checkpoint)?;
        (VectorField::Chroma(plane), size)
    } else {
        let (plane, size) = build_field(
            size,
            controls.height,
            |i| grade.property.scalar(sample(i), grade.coefficients),
            checkpoint,
        )?;
        (VectorField::Scalar(plane), size)
    };
    let mut output = reserve::<[f32; 4]>(primary.pixels().len())?;
    let mut rays = [(0.0, 0.0); VECTOR_BLUR_MAX_TAPS as usize];
    let rays = &mut rays[..controls.samples as usize];
    for (i, ray) in rays.iter_mut().enumerate() {
        let (along, weight) = grade.kind.sample(i as u32, controls.samples);
        *ray = (along, weight * controls.normalization);
    }
    for (index, original) in primary.pixels().iter().copied().enumerate() {
        if index.is_multiple_of(4096) {
            checkpoint()?;
        }
        let point = [(index % size[0]) as f32, (index / size[0]) as f32];
        let vector = grade.vector(controls, &field, dimensions, point);
        if vector == [0.0; 2] {
            output.push(original);
            continue;
        }
        let mut associated = [0.0_f32; 4];
        for &(along, weight) in rays.iter() {
            let position = [point[0] + along * vector[0], point[1] + along * vector[1]];
            for (tap, bilinear) in taps(size, position) {
                let [r, g, b, a] = primary.pixels()[tap];
                let coverage = (bilinear * weight) * a;
                associated[0] += r * coverage;
                associated[1] += g * coverage;
                associated[2] += b * coverage;
                associated[3] += coverage;
            }
        }
        let [r, g, b, a] = associated;
        if a > 0.0 {
            let [r, g, b] = [r, g, b].map(|v| (v / a).clamp(-f32::MAX, f32::MAX));
            output.push([r, g, b, a.min(1.0)]);
        } else {
            output.push([0.0; 4]);
        }
    }
    checkpoint()?;
    Ok(output)
}

fn build_field<T: crate::glass::PlaneValue, E: From<EffectFloatFrameError>>(
    size: [usize; 2],
    plan: GlassHeightPlan,
    sample: impl Fn(usize) -> T,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(Vec<T>, [usize; 2]), E> {
    let pixels = size[0].checked_mul(size[1]).ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut plane = reserve::<T>(pixels)?;
    for i in 0..pixels {
        if i.is_multiple_of(4096) {
            checkpoint()?;
        }
        plane.push(sample(i));
    }
    filter_raster_height(plane, size, plan, checkpoint)
}

fn reserve<T>(length: usize) -> Result<Vec<T>, EffectFloatFrameError> {
    let required_bytes = length
        .checked_mul(std::mem::size_of::<T>())
        .ok_or(EffectFloatFrameError::ExtentOverflow)?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| EffectFloatFrameError::AllocationUnavailable { required_bytes })?;
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        EffectGpuSpatialPass, EffectGpuStage, EffectType, PreparedEffectProgram,
    };
    use mondrian_core::{
        AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
        WorkingColorSpace,
    };

    fn authored(reference: VisualSourceReference, amount: f32) -> crate::EffectNode {
        let kind = EffectType::VectorBlur;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 7);
        for (key, value) in [
            ("vector_map", PropertyValue::VisualSource(reference)),
            ("amount", PropertyValue::Float(amount)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value)
                .unwrap();
        }
        effect
    }

    #[test]
    fn vector_blur_authoring_elides_identity_and_binds_each_typed_map() {
        let asset = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let space = WorkingColorSpace::LinearRec709;
        let identity =
            compile_clip_effect_graph(&[authored(asset, 0.0)], &[], TimelineTime::ZERO, space)
                .unwrap();
        assert!(identity.auxiliary_inputs().is_empty());
        assert!(lower_effect_graph_to_gpu_pipeline(&identity).unwrap().stages().is_empty());
        for reference in [
            asset,
            VisualSourceReference::Clip {
                clip_id: ClipId::new(),
                retime: mondrian_core::VisualSourceRetime {
                    time_offset: TimelineTime::new(-1, 4).unwrap(),
                    ..Default::default()
                },
            },
            VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            },
        ] {
            let effect = authored(reference, -12.0);
            let graph =
                compile_clip_effect_graph(&[effect], &[], TimelineTime::ZERO, space).unwrap();
            let [input] = graph.auxiliary_inputs() else {
                panic!("expected one map")
            };
            assert_eq!(input.role(), crate::AuxiliaryRole::Map);
            assert_eq!(
                graph.auxiliary_source_binding(0).unwrap().reference(),
                reference
            );
            let plan = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
            assert!(plan.requires_image_sampling());
            assert!(matches!(
                plan.stages(),
                [EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::VectorBlur { external_slot: Some(0), .. },
                    ..
                }]
            ));
        }
        let local = compile_clip_effect_graph(
            &[authored(VisualSourceReference::Unbound, 12.0)],
            &[],
            TimelineTime::ZERO,
            space,
        )
        .unwrap();
        assert!(local.auxiliary_inputs().is_empty());
        let plan = lower_effect_graph_to_gpu_pipeline(&local).unwrap();
        assert!(matches!(
            plan.stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::VectorBlur { auxiliary: None, .. },
                ..
            }]
        ));
    }

    #[test]
    fn vector_blur_strict_missing_map_fails_and_preview_bypasses_only_the_consumer() {
        let reference = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let effects = [authored(reference, 20.0)];
        let space = WorkingColorSpace::LinearRec709;
        let strict = compile_clip_effect_graph(&effects, &[], TimelineTime::ZERO, space).unwrap();
        let pixels = [[0.5; 4]];
        let view = EffectFloatFrameView::new(
            EffectFrameExtent::new(1, 1),
            crate::EffectValueFormat::new(
                crate::EffectWorkingPrecision::Float32,
                crate::EffectColorDomain::SceneLinearRgb,
                ColorFrameAlpha::StraightCoverage,
            ),
            ImageSampling::UNIT_SQUARE,
            &pixels,
        );
        assert!(matches!(
            crate::apply_compiled_effect_graph_rgba_f32(view, &strict, 0),
            Err(EffectFloatExecutionError::AuxiliaryInput(
                crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 0 }
            )),
        ));
        let preview = PreparedEffectProgram::prepare_for_auxiliary_preview(&effects, &[], space)
            .unwrap()
            .evaluate_auxiliary_preview(TimelineTime::ZERO, &[reference])
            .unwrap();
        let fallback = preview.auxiliary_preview_fallbacks().next().expect("missing map feedback");
        assert_eq!(fallback.effect_id(), effects[0].id);
        assert_eq!(
            fallback.parameter_id(),
            &EffectType::VectorBlur.parameter_id("vector_map").unwrap()
        );
        assert_eq!(fallback.reference(), reference);
        assert_eq!(
            crate::apply_compiled_effect_graph_rgba_f32(view, &preview, 0).unwrap().pixels(),
            pixels
        );
    }

    fn grade(kind: VectorBlurType, amount: f32) -> VectorBlurGrade {
        VectorBlurGrade::new(
            kind,
            amount,
            0.0,
            0.0,
            VectorBlurProperty::Lightness,
            0.0,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap()
    }

    #[test]
    fn vector_blur_natural_follows_slope_and_perpendicular_rotates_it() {
        let map = VectorField::Scalar(vec![0.0, 0.25, 0.5, 0.75, 1.0]);
        let extent = EffectFrameExtent::new(5, 1);
        let natural = grade(VectorBlurType::Natural, 12.0);
        let cross = grade(VectorBlurType::Perpendicular, 12.0);
        let controls =
            |grade: VectorBlurGrade| grade.gpu_controls(ImageSampling::UNIT_SQUARE, extent);
        assert_eq!(
            natural.vector(controls(natural), &map, [5, 1], [2.0, 0.0]),
            [12.0, 0.0]
        );
        assert_eq!(
            cross.vector(controls(cross), &map, [5, 1], [2.0, 0.0]),
            [0.0, 12.0]
        );
        assert_eq!(
            natural.vector(
                controls(natural),
                &VectorField::Scalar(vec![0.25; 5]),
                [5, 1],
                [2.0, 0.0]
            ),
            [0.0; 2]
        );
    }

    #[test]
    fn vector_blur_direction_fading_uses_signed_one_way_offsets() {
        let extent = EffectFrameExtent::new(1, 1);
        for amount in [-5.0, 5.0] {
            let grade = grade(VectorBlurType::DirectionFading, amount);
            let controls = grade.gpu_controls(ImageSampling::UNIT_SQUARE, extent);
            assert_eq!(
                grade.vector(controls, &VectorField::Scalar(vec![0.5]), [1, 1], [0.0; 2]),
                [amount, 0.0]
            );
            let (start, weight) = grade.kind.sample(0, controls.samples);
            let (end, end_weight) = grade.kind.sample(controls.samples - 1, controls.samples);
            assert!(start > 0.0 && end < 1.0);
            assert!(weight > end_weight);
        }
    }

    fn hue_grade(kind: VectorBlurType, ridge: f32, softness: f32) -> VectorBlurGrade {
        VectorBlurGrade::new(
            kind,
            10.0,
            0.0,
            ridge,
            VectorBlurProperty::Hue,
            softness,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap()
    }

    #[test]
    fn vector_blur_hue_gradient_crosses_red_by_two_hundredths_of_a_turn() {
        let left = chroma([1.0, 0.0, 0.06, 1.0]);
        let right = chroma([1.0, 0.06, 0.0, 1.0]);
        let field = VectorField::Chroma(vec![left, Vec2::X, right]);
        for kind in [
            VectorBlurType::Natural,
            VectorBlurType::ConstantLength,
            VectorBlurType::Perpendicular,
        ] {
            // The central slope is 0.01 turns/pixel. A ridge of two halves
            // the travel. Subtracting raw hues would instead give -0.49.
            let grade = hue_grade(kind, 2.0, 0.0);
            let controls =
                grade.gpu_controls(ImageSampling::UNIT_SQUARE, EffectFrameExtent::new(3, 1));
            let [x, y] = grade.vector(controls, &field, [3, 1], [1.0, 0.0]);
            let [along, across] = if kind == VectorBlurType::Perpendicular {
                [y, x]
            } else {
                [x, y]
            };
            assert!((along - 5.0).abs() < 2.0e-5, "{kind:?} {along}");
            assert_eq!(across, 0.0);
        }
        let opposing = VectorField::Chroma(vec![Vec2::X, -Vec2::X]);
        assert_eq!(opposing.difference([2, 1], [1.0, 0.0], [0.0, 0.0]), 0.0);
        assert_eq!(opposing.sample([2, 1], [0.5, 0.0]), None);
        // Moving the origin of the red sector must not introduce a seam at
        // the adjacent sector boundary. These hues are 0.02 turns apart.
        let magenta = VectorField::Chroma(vec![Vec2::new(0.94, 1.0), Vec2::new(1.0, 0.94)]);
        let delta = magenta.difference([2, 1], [1.0, 0.0], [0.0, 0.0]);
        assert!((delta - 0.02).abs() < 1.0e-6);
    }

    #[test]
    fn vector_blur_hue_survives_reduction_softening_and_fractional_windings() {
        let red_pair = [chroma([1.0, 0.0, 0.06, 1.0]), chroma([1.0, 0.06, 0.0, 1.0])];
        let extent = EffectFrameExtent::new(32, 2);
        for kind in [
            VectorBlurType::DirectionCenter,
            VectorBlurType::DirectionFading,
        ] {
            let grade = hue_grade(kind, 1.5, 18.0);
            let controls = grade.gpu_controls(ImageSampling::UNIT_SQUARE, extent);
            assert_eq!(controls.height.factor, 2);
            let (plane, size) =
                filter_raster_height(red_pair.repeat(32), [32, 2], controls.height, &mut || {
                    Ok::<_, EffectFloatFrameError>(())
                })
                .unwrap();
            assert_eq!(size, [16, 1]);
            let field = VectorField::Chroma(plane);
            let [x, y] = grade.vector(controls, &field, size, [10.0, 0.0]);
            assert!((x - 10.0).abs() < 1.0e-5 && y.abs() < 1.0e-5);
            for value in red_pair {
                let mono = VectorField::Chroma(vec![value]);
                let [x, y] = grade.vector(controls, &mono, [1, 1], [0.0; 2]);
                assert!(x > 9.9 && y.abs() < 1.0, "{kind:?} {x} {y}");
            }
            for value in [[1.0, 0.5, 0.0, 0.0], [0.25, 0.25, 0.25, 0.5]] {
                let neutral = VectorField::Chroma(vec![chroma(value)]);
                assert_eq!(grade.vector(controls, &neutral, [1, 1], [0.0; 2]), [0.0; 2]);
            }
        }
    }

    #[test]
    fn vector_blur_authored_hue_uses_chroma_in_the_graph_and_scratch_budget() {
        let space = WorkingColorSpace::LinearRec709;
        let mut effect = authored(VisualSourceReference::Unbound, 10.0);
        let kind = EffectType::VectorBlur;
        for (name, value) in [
            ("property", PropertyValue::Enum("hue".into())),
            ("blur_type", PropertyValue::Enum("direction_fading".into())),
            ("map_softness", PropertyValue::Float(2.0)),
        ] {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(name).unwrap(), value)
                .unwrap();
        }
        let graph = compile_clip_effect_graph(&[effect], &[], TimelineTime::ZERO, space).unwrap();
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        let [EffectGpuStage::Spatial {
            pass: EffectGpuSpatialPass::VectorBlur { grade: authored_grade, .. },
            ..
        }] = pipeline.stages()
        else {
            panic!("expected one vector blur pass")
        };
        assert!(authored_grade.uses_chroma_field());
        let extent = EffectFrameExtent::new(8, 1);
        let op = crate::EffectRenderOp::VectorBlur { grade: *authored_grade };
        assert_eq!(
            crate::adjustment::render_op_tile_scratch_bytes(&op, 8, 1),
            128
        );
        assert_eq!(
            grade(VectorBlurType::Natural, 1.0).scratch_bytes(extent),
            32
        );
        // Alternating hues straddle red. The source is brighter at the right,
        // so a positive one-way displacement must sample brighter red.
        let pixels: [[f32; 4]; 8] = std::array::from_fn(|i| {
            let r = 0.25 + i as f32 * 0.1;
            if i % 2 == 0 {
                [r, 0.0, 0.01, 1.0]
            } else {
                [r, 0.01, 0.0, 1.0]
            }
        });
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let input = EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &pixels);
        let result = crate::apply_compiled_effect_graph_rgba_f32(input, &graph, 0).unwrap();
        assert!(result.pixels()[2][0] > pixels[2][0] + 0.2);
    }

    #[test]
    fn vector_blur_flat_projected_map_preserves_the_original_picture() {
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let sampling = ImageSampling::UNIT_SQUARE;
        let extent = EffectFrameExtent::new(7, 5);
        let pixels = std::array::from_fn::<_, 35, _>(|i| [i as f32 * 0.125 - 2.0, 0.25, 1.5, 0.5]);
        let primary = EffectFloatFrameView::new(extent, format, sampling, &pixels);
        let map = [[0.63, 0.22, 0.41, 0.67]; 6];
        let auxiliary = crate::AuxiliaryFloatFrame {
            frame: EffectFloatFrameView::new(EffectFrameExtent::new(3, 2), format, sampling, &map),
            policy: crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
            transform: [0.85, 0.05, 0.05, -0.1, 0.95, 0.1],
        };
        let policy = AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::FrameTransform,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Clamp,
        );
        let grade = grade(VectorBlurType::ConstantLength, 500.0);
        let output = blur_pixels(
            primary,
            extent.into(),
            Some((auxiliary, policy)),
            grade,
            &mut || Ok::<_, EffectFloatFrameError>(()),
        )
        .unwrap();
        assert_eq!(output, pixels);
    }
}
