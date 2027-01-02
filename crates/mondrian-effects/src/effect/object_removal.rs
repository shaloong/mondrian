//! Targeted removal from the aligned reference window. Clip mask animation
//! describes the foreground, while reference alignment tracks the background.
//! An unbound target combines enabled masks in author order.

use std::sync::Arc;

use mondrian_core::automation::{PropertyBag, PropertyValue};

use super::{
    builtin_parameter_id, define_builtin_property, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::clean_plate::CLEAN_PLATE_MAX_REFERENCES;
use crate::EffectType;

const GROUP: &str = "物体移除";
const DEFAULT_COUNT: i64 = 30;
const DEFAULT_EDGE_EXTENSION: f32 = 4.0;
const DEFAULT_BLEND_SOFTEN: f32 = 6.0;
const MAX_EDGE_EXTENSION: f32 = 50.0;
const MAX_BLEND_SOFTEN: f32 = 50.0;
pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    define_builtin_property(
        properties,
        kind,
        "reference_count",
        GROUP,
        "取样帧数",
        PropertyValue::Int(DEFAULT_COUNT),
        Some(1.0),
        Some(CLEAN_PLATE_MAX_REFERENCES as f64),
        Some(1.0),
    );
    super::clean_plate::define_reduction(properties, kind, GROUP);
    define_builtin_property(
        properties,
        kind,
        "edge_extension",
        GROUP,
        "边缘扩展",
        PropertyValue::Float(DEFAULT_EDGE_EXTENSION),
        Some(0.0),
        Some(MAX_EDGE_EXTENSION as f64),
        Some(0.1),
    );
    define_builtin_property(
        properties,
        kind,
        "blend_soften",
        GROUP,
        "混合柔化",
        PropertyValue::Float(DEFAULT_BLEND_SOFTEN),
        Some(0.0),
        Some(MAX_BLEND_SOFTEN as f64),
        Some(0.1),
    );
    define_builtin_property(
        properties,
        kind,
        "target_mask",
        GROUP,
        "目标蒙版",
        PropertyValue::MaskReference(None),
        None,
        None,
        None,
    );
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let evaluate = super::clean_plate::plate_evaluator(kind);
    let target_id = builtin_parameter_id(kind, "target_mask");
    let soften_id = builtin_parameter_id(kind, "blend_soften");
    Arc::new(move |effect, context, graph| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let grade = evaluate(effect, context.time)?;
        let Some(PropertyValue::Float(soften)) =
            effect.evaluate_parameter(&soften_id, context.time)
        else {
            return Err(invalid("object removal: expected blend softness".into()));
        };
        let target = effect
            .evaluate_mask_reference_parameter(&target_id)
            .ok_or_else(|| invalid("object removal: expected a clip mask reference".into()))?;
        let masks = match target {
            Some(id) => graph.resolve_effect_mask(id).map(|selected| vec![selected]),
            None => graph.resolve_all_enabled_effect_masks(),
        }
        .map_err(|error| invalid(format!("object removal: {error}")))?
        .into_iter()
        .cloned()
        .collect::<Vec<_>>();
        if masks.is_empty() {
            return Ok(());
        }
        let source = graph.current_output();
        let mut matte = None;
        for mask in masks {
            let mask_source = graph.add_mask_source_with_invert(
                mask.shape,
                mask.feather,
                mask.expansion,
                mask.opacity,
                mask.invert,
            );
            matte = Some(match matte {
                None => mask_source,
                Some(left) => graph.add_mask_combine(left, mask_source, mask.mask_op),
            });
        }
        let matte = matte.expect("enabled masks are non-empty");
        graph.set_current_output(matte);
        let feathered = graph.append_matte_feather(soften).map_err(|_| {
            invalid("object removal: blend soften is outside the feather range".into())
        })?;
        graph.set_current_output(source);
        graph.append_clean_plate(grade).map_err(|_| {
            invalid("object removal: unable to allocate the reference plate".into())
        })?;
        let plate = graph.current_output();
        let output = graph.add_matte_mix(source, plate, feathered);
        graph.set_current_output(output);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean_plate::{CleanPlateAlignmentMode, CleanPlateSampling};
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, AuxiliaryFloatFrame,
        AuxiliaryFloatInput, AuxiliaryPolicy, EffectExecutionSession, EffectFloatFrameView,
        EffectFrameExtent, EffectProcessorControl, EffectTemporalInputExtent, EffectType,
        EffectValueFormat, EffectWorkingPrecision, MaskEvaluation, MaskShape,
    };
    use mondrian_core::{
        ColorFrameAlpha, ImageSampling, ParameterUnit, TimelineTime, WorkingColorSpace,
    };
    use std::sync::Arc;

    fn compile_with_masks(
        values: &[(&str, PropertyValue)],
        masks: &[crate::MaskComponent],
    ) -> Result<Arc<crate::CompiledEffectGraph>, EffectGraphBuildError> {
        let kind = EffectType::ObjectRemoval;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 6);
        for (key, value) in values {
            effect
                .set_static_value_by_parameter(&kind.parameter_id(key).unwrap(), value.clone())
                .unwrap();
        }
        compile_clip_effect_graph(
            &[effect],
            masks,
            TimelineTime::ZERO,
            WorkingColorSpace::LinearRec709,
        )
    }

    #[test]
    fn object_removal_defaults_and_schema_units_match_the_workbook() {
        let kind = EffectType::ObjectRemoval;
        let definition = crate::effect_definition(&kind).unwrap();
        assert_eq!(kind.display_name(), "物体移除");
        assert_eq!(kind.key(), "builtin.object_removal");
        assert_eq!(kind.property_namespace(), "object_removal");
        assert_eq!(kind.category_path(), vec!["擦除物体"]);
        let controls = [
            (
                "reference_count",
                "取样帧数",
                PropertyValue::Int(30),
                ParameterUnit::Unitless,
            ),
            (
                "sampling",
                "取样方式",
                PropertyValue::Enum("median".into()),
                ParameterUnit::Unitless,
            ),
            (
                "alignment",
                "对齐模式",
                PropertyValue::Enum("stable".into()),
                ParameterUnit::Unitless,
            ),
            (
                "edge_extension",
                "边缘扩展",
                PropertyValue::Float(4.0),
                ParameterUnit::Pixels,
            ),
            (
                "blend_soften",
                "混合柔化",
                PropertyValue::Float(6.0),
                ParameterUnit::Pixels,
            ),
            (
                "target_mask",
                "目标蒙版",
                PropertyValue::MaskReference(None),
                ParameterUnit::Unitless,
            ),
        ];
        for (order, (key, name, default, unit)) in controls.iter().enumerate() {
            let p = definition.default_properties.property(&kind.property_path(key)).unwrap();
            assert_eq!(p.descriptor.display_name, *name);
            assert_eq!(p.descriptor.schema.unit, *unit);
            assert_eq!(p.descriptor.ui_metadata.display_order, Some(order as u32));
            assert_eq!(p.evaluate(TimelineTime::ZERO), *default);
        }
    }

    #[test]
    fn object_removal_without_an_enabled_mask_is_identity() {
        let graph = compile_with_masks(&[], &[]).unwrap();
        assert!(graph.auxiliary_inputs().is_empty());
        assert_eq!(
            graph.primary_temporal_input_extent().unwrap(),
            EffectTemporalInputExtent::UNBOUNDED
        );
    }

    fn mask(name: &str) -> crate::MaskComponent {
        crate::MaskComponent::new(name.into(), crate::MaskEvaluation::default())
    }

    #[test]
    fn only_the_kernels_after_mask_upload_have_device_execution_modes() {
        use crate::{EffectExecutionModes as Modes, EffectGraphNodeKind as Kind};
        let graph = compile_with_masks(&[], &[mask("left"), mask("right")]).unwrap();
        let stage = graph
            .stage_bindings()
            .iter()
            .find(|stage| {
                stage.native_mask_pipeline()
                    == Some(crate::graph::NativeMaskPipeline::ObjectRemoval)
            })
            .unwrap();
        assert_eq!(stage.contract().execution_modes, Modes::CPU_F32);
        assert_eq!(stage.emitted_nodes().len(), 7);
        for id in stage.emitted_nodes() {
            let expected = match &graph.graph().node(*id).unwrap().kind {
                Kind::MaskSource { .. } | Kind::ExternalInput { .. } => Modes::CPU_F32,
                Kind::MaskCombine { .. }
                | Kind::MatteMix { .. }
                | Kind::AuxiliaryEffect { .. }
                | Kind::DomainEffect { .. } => Modes::CPU_F32.union(Modes::GPU_F32),
                other => panic!("unexpected removal node {other:?}"),
            };
            assert_eq!(graph.node_execution_modes(*id), Some(expected), "{id:?}");
        }
    }

    #[test]
    fn enabled_mask_builds_a_stable_clean_plate() {
        let masks = [mask("removal region")];
        let graph = compile_with_masks(&[], &masks).unwrap();
        let [spec] = graph.auxiliary_inputs() else {
            panic!("expected one clean plate auxiliary")
        };
        assert_eq!(graph.auxiliary_inputs().len(), 1);
        assert_eq!(spec.role(), crate::AuxiliaryRole::Layer);
        let (_, grade) = graph.clean_plate_binding(spec.slot()).unwrap();
        assert_eq!(grade.count(), 30);
        assert_eq!(grade.sampling(), CleanPlateSampling::Median);
        assert_eq!(grade.alignment(), CleanPlateAlignmentMode::Stable);
        assert_eq!(grade.edge_extension(), 4.0);
        // A real plate binding restricts the internal graph to the current
        // frame plus its explicit auxiliary slot. Only the authored definition
        // envelope is unbounded because the host requests the reference window.
        assert_eq!(
            graph.primary_temporal_input_extent().unwrap(),
            EffectTemporalInputExtent::CURRENT_FRAME
        );
    }

    #[test]
    fn disabled_masks_are_not_consumed() {
        let mut disabled = mask("disabled");
        disabled.enabled = false;
        let graph = compile_with_masks(&[], &[disabled]).unwrap();
        assert!(graph.auxiliary_inputs().is_empty());
        assert_eq!(
            graph.primary_temporal_input_extent().unwrap(),
            EffectTemporalInputExtent::UNBOUNDED
        );
    }

    fn render_removal(soften: f32, width: usize) -> Vec<[f32; 4]> {
        let shape = MaskShape::Rectangle {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 1.0,
            corner_radius: 0.0,
        };
        let matte = crate::MaskComponent::new(
            "removal region".into(),
            MaskEvaluation { shape, ..MaskEvaluation::default() },
        );
        let graph = compile_with_masks(&[("blend_soften", PropertyValue::Float(soften))], &[matte])
            .unwrap();
        render_graph(&graph, width)
    }

    fn render_graph(graph: &crate::CompiledEffectGraph, width: usize) -> Vec<[f32; 4]> {
        let [spec] = graph.auxiliary_inputs() else {
            panic!("expected one clean plate auxiliary")
        };
        let extent = EffectFrameExtent::new(width as u32, 1);
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            crate::EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let source = vec![[1.0, 0.75, 0.5, 0.75]; width];
        let plate = vec![[4.0, 2.0, 1.0, 0.5]; width];
        let source_view =
            EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &source);
        let plate_view =
            EffectFloatFrameView::new(extent, format, ImageSampling::UNIT_SQUARE, &plate);
        let bindings = [AuxiliaryFloatInput {
            slot: spec.slot(),
            raster: AuxiliaryFloatFrame::new(plate_view, AuxiliaryPolicy::MATCH_PRIMARY),
        }];
        let output = EffectExecutionSession::default()
            .apply_compiled_rgba_f32_with_auxiliary(
                source_view,
                graph,
                0,
                &bindings,
                &mut EffectProcessorControl::uncancelled(),
            )
            .unwrap();
        output.pixels().to_vec()
    }

    #[test]
    fn removal_target_excludes_unrelated_masks_and_keeps_background_alignment_independent() {
        let make = |x| {
            crate::MaskComponent::new(
                "region".into(),
                MaskEvaluation {
                    shape: MaskShape::Rectangle {
                        x,
                        y: 0.0,
                        width: 0.5,
                        height: 1.0,
                        corner_radius: 0.0,
                    },
                    ..MaskEvaluation::default()
                },
            )
        };
        let left = make(0.0);
        let right = make(0.5);
        let selected = ("target_mask", PropertyValue::MaskReference(Some(left.id)));
        let values = [
            selected,
            ("alignment", PropertyValue::Enum("following".into())),
            ("blend_soften", PropertyValue::Float(0.0)),
        ];
        let both = [right, left.clone()];
        let graph = compile_with_masks(&values, &both).unwrap();
        let slot = graph.auxiliary_inputs()[0].slot();
        assert_eq!(
            graph.clean_plate_binding(slot).unwrap().1.alignment(),
            CleanPlateAlignmentMode::Following
        );
        assert_eq!(render_graph(&graph, 4), render_removal(0.0, 4));
        assert_ne!(
            render_graph(&graph, 4),
            render_graph(&compile_with_masks(&values[1..], &both).unwrap(), 4)
        );
        assert!(compile_with_masks(&values, &both[..1]).is_err());
        let mut disabled = left.clone();
        disabled.enabled = false;
        assert!(compile_with_masks(&values, std::slice::from_ref(&disabled)).is_err());
        assert!(compile_with_masks(&values, &[disabled, left]).is_err());
    }

    #[test]
    fn removal_replaces_only_the_feathered_matte_region_and_keeps_source_alpha() {
        let source = [[1.0, 0.75, 0.5, 0.75]; 4];
        let plate = [[4.0, 2.0, 1.0, 0.5]; 4];
        let output = render_removal(0.0, 4);
        for (index, pixel) in output.iter().enumerate() {
            let expected = if index < 2 {
                plate[index]
            } else {
                source[index]
            };
            assert_eq!(pixel[0], expected[0], "pixel {index}");
            assert_eq!(pixel[1], expected[1], "pixel {index}");
            assert_eq!(pixel[2], expected[2], "pixel {index}");
            assert_eq!(
                pixel[3], source[index][3],
                "alpha preserved at pixel {index}"
            );
        }
    }

    #[test]
    fn nonzero_blend_soften_feathers_the_replacement_boundary() {
        let hard = render_removal(0.0, 32);
        let soft = render_removal(6.0, 32);
        assert_ne!(hard, soft, "blend soften must reach the mask feather stage");
        let source = [1.0, 0.75, 0.5];
        let plate = [4.0, 2.0, 1.0];
        let blended = soft
            .iter()
            .filter(|pixel| {
                let [red, green, blue, _] = **pixel;
                [red, green, blue] != source && [red, green, blue] != plate
            })
            .count();
        assert!(
            blended > 0,
            "the softened boundary should contain partial coverage"
        );
        for pixel in &soft {
            assert_eq!(pixel[3], 0.75, "RGB feathering preserves source alpha");
        }
    }

    #[test]
    fn authored_count_sampling_and_edge_reach_the_clean_plate_grade() {
        let matte = mask("removal region");
        for (sampling, expected, count, edge) in [
            ("median", CleanPlateSampling::Median, 30, 4.0),
            ("average", CleanPlateSampling::Average, 1, 0.0),
            ("maximum", CleanPlateSampling::Maximum, 200, 50.0),
        ] {
            let graph = compile_with_masks(
                &[
                    ("reference_count", PropertyValue::Int(count)),
                    ("sampling", PropertyValue::Enum(sampling.into())),
                    ("edge_extension", PropertyValue::Float(edge)),
                ],
                std::slice::from_ref(&matte),
            )
            .unwrap();
            let [spec] = graph.auxiliary_inputs() else {
                panic!("expected one clean plate auxiliary")
            };
            let (_, grade) = graph.clean_plate_binding(spec.slot()).unwrap();
            assert_eq!(grade.count(), count as usize, "{sampling} count");
            assert_eq!(grade.sampling(), expected, "{sampling} method");
            assert_eq!(grade.edge_extension(), edge, "{sampling} edge");
            assert_eq!(grade.alignment(), CleanPlateAlignmentMode::Stable);
        }
    }

    #[test]
    fn schema_rejects_wrong_types_unknown_sampling_and_out_of_range_values() {
        let kind = EffectType::ObjectRemoval;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        let id = |key| kind.parameter_id(key).unwrap();
        for (key, value) in [
            ("reference_count", PropertyValue::Float(30.0)),
            ("reference_count", PropertyValue::Int(0)),
            ("reference_count", PropertyValue::Int(201)),
            ("sampling", PropertyValue::Enum("mode".into())),
            ("edge_extension", PropertyValue::Int(4)),
            ("edge_extension", PropertyValue::Float(-0.01)),
            ("edge_extension", PropertyValue::Float(50.01)),
            ("blend_soften", PropertyValue::Float(f32::NAN)),
            ("blend_soften", PropertyValue::Float(51.0)),
        ] {
            assert!(
                effect.set_static_value_by_parameter(&id(key), value).is_err(),
                "{key} should reject the authored value"
            );
        }
    }
}
