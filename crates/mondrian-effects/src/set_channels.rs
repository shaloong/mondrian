//! Independent source selections for the four output channels (CHN-06).

use crate::{
    adjustment::EffectRasterRegion, channel_combiner::sample_slot, AuxiliaryFloatFrame,
    AuxiliarySampling, ChannelCombinerDerived, ChannelCombinerSlot,
};
use std::hash::{Hash, Hasher};

/// Channel or constant selected for one output component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SetChannelsSource {
    Red = 0,
    Green = 1,
    Blue = 2,
    Alpha = 3,
    Luminance = 4,
    Hue = 7,
    Lightness = 5,
    Saturation = 6,
    Full = 8,
    Off = 9,
}

impl SetChannelsSource {
    /// Host menu order.
    pub const OPTIONS: &[(&str, &str, Self)] = &[
        ("red", "红色", Self::Red),
        ("green", "绿色", Self::Green),
        ("blue", "蓝色", Self::Blue),
        ("alpha", "Alpha", Self::Alpha),
        ("luminance", "亮度", Self::Luminance),
        ("hue", "色相", Self::Hue),
        ("lightness", "明度", Self::Lightness),
        ("saturation", "饱和度", Self::Saturation),
        ("full", "全量", Self::Full),
        ("off", "关闭", Self::Off),
    ];

    /// The input-independent modes need no bound raster.
    pub fn is_constant(self) -> bool {
        matches!(self, Self::Full | Self::Off)
    }

    fn sample(self, pixel: [f32; 4], coefficients: [f32; 3]) -> f32 {
        let slot = match self {
            Self::Red => ChannelCombinerSlot::Channel(0),
            Self::Green => ChannelCombinerSlot::Channel(1),
            Self::Blue => ChannelCombinerSlot::Channel(2),
            Self::Alpha => ChannelCombinerSlot::Channel(3),
            Self::Luminance => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Luminance),
            Self::Hue => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Hue),
            Self::Lightness => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Lightness),
            Self::Saturation => ChannelCombinerSlot::Derived(ChannelCombinerDerived::Saturation),
            Self::Full => return 1.0,
            Self::Off => return 0.0,
        };
        sample_slot(pixel, slot, coefficients)
    }
}

/// Validated slots and sampling layout of a Set Channels operation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetChannelsGrade {
    slots: [Option<SetChannelsSource>; 4],
    stretch: bool,
    coefficients: [f32; 3],
}

/// Invalid working-space parameters for Set Channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SetChannelsError {
    #[error("Set Channels requires finite working-space luminance coefficients")]
    Coefficients,
}

impl SetChannelsGrade {
    /// The four slots address R, G, B and A. An absent slot keeps that output component.
    pub fn new(
        slots: [Option<SetChannelsSource>; 4],
        stretch: bool,
        coefficients: [f32; 3],
    ) -> Result<Self, SetChannelsError> {
        if !coefficients.into_iter().all(f32::is_finite) {
            return Err(SetChannelsError::Coefficients);
        }
        Ok(Self { slots, stretch, coefficients })
    }

    /// Filter the actual source grid. Fitting extends edge texels to the frame
    /// boundary, while centered sources leave uncovered areas transparent.
    pub const fn auxiliary_sampling(self) -> AuxiliarySampling {
        let boundary = if self.stretch {
            crate::AuxiliaryOutOfBounds::Clamp
        } else {
            crate::AuxiliaryOutOfBounds::Transparent
        };
        AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::PrimaryGrid,
            crate::AuxiliaryFilter::Linear,
            boundary,
        )
    }

    /// Whether a primary-only pass can be skipped.
    pub fn is_unary_identity(self) -> bool {
        self.slots
            .iter()
            .enumerate()
            .all(|(i, slot)| slot.is_none_or(|source| source as usize == i))
    }

    /// An opaque input stays opaque for these primary-only alpha settings.
    pub fn unary_preserves_opaque_input(self) -> bool {
        matches!(
            self.slots[3],
            None | Some(SetChannelsSource::Alpha | SetChannelsSource::Full)
        )
    }

    /// Whether a primary-only operation can create coverage in a transparent pixel.
    pub fn unary_authors_coverage(self) -> bool {
        self.slots[3].is_some_and(|source| {
            !matches!(source, SetChannelsSource::Alpha | SetChannelsSource::Off)
        })
    }

    /// Packed slot codes, layout flag, and working-space luminance coefficients.
    pub fn gpu_controls(self) -> ([f32; 4], [f32; 4]) {
        let codes = self.slots.into_iter().enumerate().fold(0_u16, |word, (i, slot)| {
            word | (slot.map_or(15, |source| source as u16) << (4 * i))
        });
        let [r, g, b] = self.coefficients;
        (
            [
                f32::from(codes),
                f32::from(u8::from(self.stretch)),
                0.0,
                0.0,
            ],
            [r, g, b, 0.0],
        )
    }

    pub(crate) fn hash_state(self, state: &mut impl Hasher) {
        self.slots.hash(state);
        self.stretch.hash(state);
        self.coefficients.map(f32::to_bits).hash(state);
    }

    /// Takes all selected values from a frozen sample before writing any destination components.
    pub fn apply_pixel(self, pixel: [f32; 4], source: [f32; 4]) -> [f32; 4] {
        let mut output = pixel;
        for (component, slot) in output.iter_mut().zip(self.slots) {
            if let Some(channel) = slot {
                *component = channel.sample(source, self.coefficients);
            }
        }
        if self.slots[3].is_some() {
            output[3] = output[3].clamp(0.0, 1.0);
        }
        output
    }
}

/// Applies a primary-only grade to a complete Float32 frame.
#[must_use]
pub fn set_channels_frame_f32(
    pixels: &mut [[f32; 4]],
    width: usize,
    height: usize,
    grade: SetChannelsGrade,
) -> bool {
    if width.checked_mul(height) != Some(pixels.len()) {
        return false;
    }
    let Ok(()) =
        apply_set_channels_controlled(pixels, grade, &mut || Ok::<_, std::convert::Infallible>(()));
    true
}

pub(crate) fn apply_set_channels_controlled<E>(
    pixels: &mut [[f32; 4]],
    grade: SetChannelsGrade,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<(), E> {
    if grade.is_unary_identity() {
        return Ok(());
    }
    for chunk in pixels.chunks_mut(4096) {
        checkpoint()?;
        for pixel in chunk {
            *pixel = grade.apply_pixel(*pixel, *pixel);
        }
    }
    Ok(())
}

pub(crate) fn apply_set_channels_auxiliary_controlled<E>(
    pixels: &mut [[f32; 4]],
    region: EffectRasterRegion,
    frame: AuxiliaryFloatFrame<'_>,
    grade: SetChannelsGrade,
    sampling: AuxiliarySampling,
    checkpoint: &mut impl FnMut() -> Result<(), E>,
) -> Result<bool, E> {
    if !region.is_valid_for(pixels.len()) || frame.frame.extent().is_empty() {
        return Ok(false);
    }
    let width = region.width() as usize;
    let primary = [region.frame_width() as f32, region.frame_height() as f32];
    let dims = frame.frame.extent();
    let secondary = [dims.width() as f32, dims.height() as f32];
    for (chunk_index, chunk) in pixels.chunks_mut(4096).enumerate() {
        checkpoint()?;
        for (in_chunk, pixel) in chunk.iter_mut().enumerate() {
            let index = chunk_index * 4096 + in_chunk;
            let center = [
                region.x() as f32 + (index % width) as f32 + crate::PIXEL_CENTRE,
                region.y() as f32 + (index / width) as f32 + crate::PIXEL_CENTRE,
            ];
            let uv: [f32; 2] = if grade.stretch {
                std::array::from_fn(|i| center[i] / primary[i])
            } else {
                std::array::from_fn(|i| {
                    (center[i] - (primary[i] - secondary[i]) * 0.5) / secondary[i]
                })
            };
            let source = if uv.into_iter().all(|u| (0.0..=1.0).contains(&u)) {
                crate::sample_auxiliary_f32(frame, uv, sampling)
            } else {
                [0.0; 4]
            };
            *pixel = grade.apply_pixel(*pixel, source);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        lower_effect_graph_to_gpu_plan, AuxiliaryRole, CompiledEffectGraph, EffectGpuSpatialPass,
        EffectGpuStage, EffectType,
    };
    use mondrian_core::{
        AssetId, ClipId, PropertyValue, SequenceId, TimelineTime, VisualSourceReference,
        WorkingColorSpace,
    };
    use std::sync::Arc;

    fn compile(values: &[(&str, PropertyValue)]) -> Arc<CompiledEffectGraph> {
        let kind = EffectType::SetChannels;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 9);
        for (key, value) in values {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value.clone())
                .unwrap();
        }
        compile_clip_effect_graph(
            &[effect],
            &[],
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
        .unwrap()
    }

    #[test]
    fn set_channels_uses_the_original_sample_for_a_simultaneous_swap_and_alpha() {
        let grade = SetChannelsGrade::new(
            [
                Some(SetChannelsSource::Green),
                Some(SetChannelsSource::Red),
                None,
                Some(SetChannelsSource::Red),
            ],
            true,
            [0.2126, 0.7152, 0.0722],
        )
        .unwrap();
        let source = [1.4, 0.3, 0.2, 0.0];
        assert_eq!(grade.apply_pixel(source, source), [0.3, 1.4, 0.2, 1.0]);
        assert!(grade.unary_authors_coverage());
        assert!(!grade.unary_preserves_opaque_input());
    }

    #[test]
    fn set_channels_default_is_identity_and_constants_ignore_bound_layers() {
        let graph = compile(&[]);
        assert!(lower_effect_graph_to_gpu_plan(&graph).unwrap().operations().is_empty());
        assert!(graph.auxiliary_inputs().is_empty());

        let graph = compile(&[
            (
                "alpha_source",
                PropertyValue::VisualSource(VisualSourceReference::Asset {
                    asset_id: AssetId::new(),
                    retime: Default::default(),
                }),
            ),
            ("alpha_channel", PropertyValue::Enum("full".into())),
        ]);
        assert!(graph.auxiliary_inputs().is_empty());
        let plan = lower_effect_graph_to_gpu_plan(&graph).unwrap();
        let [crate::EffectGpuPointOp::SetChannels { grade }] = plan.operations() else {
            panic!("expected a single Set Channels point op");
        };
        let mut pixels = [[0.125, 0.25, 0.5, 0.0]];
        assert!(set_channels_frame_f32(&mut pixels, 1, 1, *grade));
        assert_eq!(pixels, [[0.125, 0.25, 0.5, 1.0]]);
    }

    #[test]
    fn set_channels_binds_each_asset_clip_and_sequence_output_independently() {
        let asset = VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let references = [
            asset,
            VisualSourceReference::Clip { clip_id: ClipId::new(), retime: Default::default() },
            VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            },
            asset,
        ];
        let parameters = ["red_source", "green_source", "blue_source", "alpha_source"];
        let values = std::array::from_fn::<_, 4, _>(|i| {
            (parameters[i], PropertyValue::VisualSource(references[i]))
        });
        let graph = compile(&values);
        assert_eq!(graph.auxiliary_inputs().len(), 4);
        let pipeline = lower_effect_graph_to_gpu_pipeline(&graph).unwrap();
        assert_eq!(pipeline.stages().len(), 4);
        for (index, reference) in references.into_iter().enumerate() {
            let slot = index as u32;
            let binding = graph.auxiliary_source_binding(slot).unwrap();
            assert_eq!(binding.reference(), reference);
            assert_eq!(
                binding.parameter_id(),
                &EffectType::SetChannels.parameter_id(parameters[index]).unwrap()
            );
            assert_eq!(graph.auxiliary_inputs()[index].role(), AuxiliaryRole::Layer);
            assert!(matches!(
                pipeline.stages()[index],
                EffectGpuStage::Spatial {
                    pass: EffectGpuSpatialPass::SetChannels { external_slot: Some(bound), .. },
                    ..
                } if bound == slot
            ));
        }
    }

    #[test]
    fn set_channels_missing_one_source_bypasses_the_consumer_only_in_preview() {
        let kind = EffectType::SetChannels;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let asset = || VisualSourceReference::Asset {
            asset_id: AssetId::new(),
            retime: Default::default(),
        };
        let missing = asset();
        let missing_parameter = kind.parameter_id("alpha_source").unwrap();
        for (parameter, reference) in [
            (kind.parameter_id("red_source").unwrap(), asset()),
            (missing_parameter.clone(), missing),
        ] {
            effect
                .set_static_value_by_parameter(&parameter, PropertyValue::VisualSource(reference))
                .unwrap();
        }
        let space = WorkingColorSpace::LinearRec709;
        let effects = std::slice::from_ref(&effect);
        let strict = compile_clip_effect_graph(effects, &[], TimelineTime::ZERO, space).unwrap();
        assert_eq!(strict.auxiliary_inputs().len(), 2);
        let format = crate::EffectValueFormat::new(
            crate::EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightCoverage,
        );
        let extent = crate::EffectFrameExtent::new(1, 1);
        let sampling = mondrian_core::ImageSampling::UNIT_SQUARE;
        let pixels = [[0.125, 0.25, 0.5, 0.75]];
        let frame = crate::EffectFloatFrameView::new(extent, format, sampling, &pixels);
        let red = crate::AuxiliaryFloatInput {
            slot: 0,
            raster: AuxiliaryFloatFrame::new(
                frame,
                crate::AuxiliaryPolicy::new(crate::AuxiliaryResolution::Authored),
            ),
        };
        assert!(matches!(
            crate::EffectExecutionSession::default().apply_compiled_rgba_f32_with_auxiliary(
                frame,
                &strict,
                0,
                &[red],
                &mut crate::EffectProcessorControl::uncancelled(),
            ),
            Err(crate::EffectFloatExecutionError::AuxiliaryInput(
                crate::EffectExecutionError::AuxiliaryFrameMissing { slot: 1 },
            ))
        ));

        let preview =
            crate::PreparedEffectProgram::prepare_for_auxiliary_preview(effects, &[], space)
                .unwrap()
                .evaluate_auxiliary_preview(TimelineTime::ZERO, &[missing])
                .unwrap();
        assert!(preview.auxiliary_inputs().is_empty());
        let fallbacks = preview.auxiliary_preview_fallbacks().collect::<Vec<_>>();
        let [fallback] = fallbacks.as_slice() else {
            panic!("expected one skipped Set Channels consumer");
        };
        assert_eq!(fallback.effect_id(), effect.id);
        assert_eq!(fallback.parameter_id(), &missing_parameter);
        assert_eq!(fallback.reference(), missing);
        assert_eq!(
            fallback.cause(),
            crate::AuxiliaryPreviewFallbackCause::Unavailable
        );
    }
}
