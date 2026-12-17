//! Authoring and graph lowering for Anaglyph / Stereo.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectColorDomainContract, EffectGraphBuildError, EffectGraphBuilder,
};
use crate::{
    AnaglyphStereoGrade, AnaglyphStereoUnits, AnaglyphStereoViewMode, AuxiliaryRole,
    EffectColorDomain, EffectNode, EffectRenderOp, EffectType, EffectValueFormat,
    EffectWorkingPrecision,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ColorFrameAlpha, VisualSourceReference,
};
use std::sync::Arc;

const GROUP: &str = "立体 3D";

fn invalid(effect: &EffectNode, reason: String) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason,
    }
}

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    define_builtin_property(
        properties,
        kind,
        "left_view_source",
        GROUP,
        "左视图",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    define_builtin_property(
        properties,
        kind,
        "right_view_source",
        GROUP,
        "右视图",
        PropertyValue::VisualSource(VisualSourceReference::Unbound),
        None,
        None,
        None,
    );
    define_builtin_property(
        properties,
        kind,
        "scene_convergence",
        GROUP,
        "场景融合",
        PropertyValue::Float(0.0),
        Some(-32768.0),
        Some(32768.0),
        Some(1.0),
    );
    define_builtin_property(
        properties,
        kind,
        "vertical_alignment",
        GROUP,
        "垂直对齐",
        PropertyValue::Float(0.0),
        Some(-32768.0),
        Some(32768.0),
        Some(1.0),
    );
    define_builtin_enum_property(
        properties,
        kind,
        "units",
        GROUP,
        "单位",
        "pixels",
        [
            AnaglyphStereoUnits::Pixels,
            AnaglyphStereoUnits::PercentOfSource,
        ]
        .into_iter()
        .map(|units| {
            let key = units.key();
            let label = match units {
                AnaglyphStereoUnits::Pixels => "像素",
                AnaglyphStereoUnits::PercentOfSource => "源尺寸百分比",
            };
            ParameterEnumOption::new(
                key,
                label,
                format!("mondrian.effect.anaglyph_stereo.units.{key}"),
            )
        })
        .collect(),
    );
    define_builtin_property(
        properties,
        kind,
        "swap_left_right",
        GROUP,
        "左右互换",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        kind,
        "view_mode",
        GROUP,
        "3D 视图",
        "stereo_pair",
        AnaglyphStereoViewMode::ALL
            .into_iter()
            .map(|mode| {
                let key = mode.key();
                ParameterEnumOption::new(
                    key,
                    mode.label_zh(),
                    format!("mondrian.effect.anaglyph_stereo.view_mode.{key}"),
                )
            })
            .collect(),
    );
    define_builtin_property(
        properties,
        kind,
        "balance",
        GROUP,
        "平衡",
        PropertyValue::Float(8.0),
        Some(0.0),
        Some(50.0),
        Some(0.5),
    );
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let left_view = builtin_parameter_id(kind, "left_view_source");
    let right_view = builtin_parameter_id(kind, "right_view_source");
    let convergence = builtin_parameter_id(kind, "scene_convergence");
    let alignment = builtin_parameter_id(kind, "vertical_alignment");
    let units = builtin_parameter_id(kind, "units");
    let swap = builtin_parameter_id(kind, "swap_left_right");
    let view_mode = builtin_parameter_id(kind, "view_mode");
    let balance = builtin_parameter_id(kind, "balance");

    Arc::new(move |effect, context, graph| {
        let Some(view_mode_key) = effect.evaluate_enum_parameter(&view_mode, context.time) else {
            return Err(invalid(effect, "无效的 3D 视图".to_owned()));
        };
        let Some(view_mode) = AnaglyphStereoViewMode::from_key(&view_mode_key) else {
            return Err(invalid(effect, format!("无效的 3D 视图 {view_mode_key}")));
        };
        let Some(units_key) = effect.evaluate_enum_parameter(&units, context.time) else {
            return Err(invalid(effect, "无效的单位".to_owned()));
        };
        let Some(units) = AnaglyphStereoUnits::from_key(&units_key) else {
            return Err(invalid(effect, format!("无效的单位 {units_key}")));
        };
        let Some(PropertyValue::Bool(swap_left_right)) =
            effect.evaluate_parameter(&swap, context.time)
        else {
            return Err(invalid(effect, "无效的左右互换".to_owned()));
        };
        let Some(PropertyValue::Float(scene_convergence)) =
            effect.evaluate_parameter(&convergence, context.time)
        else {
            return Err(invalid(effect, "无效的场景融合".to_owned()));
        };
        let Some(PropertyValue::Float(vertical_alignment)) =
            effect.evaluate_parameter(&alignment, context.time)
        else {
            return Err(invalid(effect, "无效的垂直对齐".to_owned()));
        };
        let Some(PropertyValue::Float(balance)) = effect.evaluate_parameter(&balance, context.time)
        else {
            return Err(invalid(effect, "无效的平衡".to_owned()));
        };
        let grade = AnaglyphStereoGrade::new(
            view_mode,
            units,
            swap_left_right,
            scene_convergence,
            vertical_alignment,
            balance,
        )
        .map_err(|error| invalid(effect, error.to_string()))?;

        match effect.evaluate_visual_source_parameter(&right_view) {
            None => return Err(invalid(effect, "无效的右视图".to_owned())),
            Some(VisualSourceReference::Unbound) => {
                return Err(invalid(effect, "右视图未绑定".to_owned()));
            }
            Some(_) => {}
        }
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let primary = match effect.evaluate_visual_source_parameter(&left_view) {
            Some(VisualSourceReference::Unbound) => graph.current_output(),
            Some(_) => graph.append_visual_source_input(
                effect,
                &left_view,
                format,
                EffectColorDomainContract::SCENE_LINEAR,
            )?,
            None => return Err(invalid(effect, "无效的左视图".to_owned())),
        };
        let auxiliary = graph.append_visual_source_input(
            effect,
            &right_view,
            format,
            EffectColorDomainContract::SCENE_LINEAR,
        )?;
        let sampling = crate::AuxiliarySampling::new(
            crate::AuxiliaryCoordinateMapping::PrimaryGrid,
            crate::AuxiliaryFilter::Linear,
            crate::AuxiliaryOutOfBounds::Transparent,
        );
        let output = graph.add_auxiliary_effect(
            primary,
            auxiliary,
            EffectRenderOp::AnaglyphStereo { grade },
            AuxiliaryRole::Layer,
            sampling,
        );
        graph.set_current_output(output);
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        anaglyph_stereo_frame_f32, apply_anaglyph_stereo_auxiliary_controlled, AnaglyphStereoGrade,
        AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliarySampling,
        CompiledEffectGraph, EffectExecutionSession, EffectFloatExecutionError, EffectFloatFrame,
        EffectFloatFrameView, EffectFrameExtent, EffectGraphNodeKind, EffectProcessorControl,
        PreparedEffectProgram,
    };
    use mondrian_core::{
        AssetId, ImageSampling, PropertyValue, TimelineTime, VisualSourceRetime, WorkingColorSpace,
    };

    fn time() -> TimelineTime {
        TimelineTime::new(0, 25).expect("valid test time")
    }

    fn reference(asset_id: AssetId) -> VisualSourceReference {
        VisualSourceReference::Asset { asset_id, retime: VisualSourceRetime::default() }
    }

    fn authored(parameters: &[(&str, PropertyValue)]) -> EffectNode {
        let kind = EffectType::AnaglyphStereo;
        let mut effect = crate::instantiate_effect_node(kind.clone()).expect("instantiate");
        for (name, value) in parameters {
            let parameter = kind.parameter_id(name).expect("known parameter");
            effect
                .set_static_value_by_parameter(&parameter, value.clone())
                .unwrap_or_else(|error| panic!("{name} should be assignable: {error:?}"));
        }
        effect
    }

    fn compile(
        effect: &EffectNode,
    ) -> Result<std::sync::Arc<CompiledEffectGraph>, EffectGraphBuildError> {
        PreparedEffectProgram::prepare(
            std::slice::from_ref(effect),
            &[],
            WorkingColorSpace::LinearRec709,
        )
        .and_then(|program| program.evaluate(time()))
    }

    fn grade_of(compiled: &CompiledEffectGraph) -> AnaglyphStereoGrade {
        let mut grades = compiled.graph().nodes.iter().filter_map(|node| match &node.kind {
            EffectGraphNodeKind::AuxiliaryEffect {
                op: EffectRenderOp::AnaglyphStereo { grade },
                ..
            } => Some(*grade),
            _ => None,
        });
        let grade = grades.next().expect("one anaglyph stereo node");
        assert!(grades.next().is_none(), "only one anaglyph stereo node");
        grade
    }

    fn format() -> EffectValueFormat {
        EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        )
    }

    fn view(pixels: &[[f32; 4]], width: u32, height: u32) -> EffectFloatFrameView<'_> {
        EffectFloatFrameView::new(
            EffectFrameExtent::new(width, height),
            format(),
            ImageSampling::UNIT_SQUARE,
            pixels,
        )
    }

    fn bindings<'a>(
        compiled: &CompiledEffectGraph,
        images: &'a [(VisualSourceReference, &'a [[f32; 4]])],
        width: u32,
        height: u32,
    ) -> Vec<AuxiliaryFloatInput<'a>> {
        compiled
            .auxiliary_source_bindings()
            .map(|binding| {
                let (_, pixels) = images
                    .iter()
                    .find(|(reference, _)| *reference == binding.reference())
                    .unwrap_or_else(|| panic!("test supplies every referenced source"));
                AuxiliaryFloatInput {
                    slot: binding.slot(),
                    raster: AuxiliaryFloatFrame::new(
                        view(pixels, width, height),
                        AuxiliaryPolicy::MATCH_PRIMARY,
                    ),
                }
            })
            .collect()
    }

    fn render(
        compiled: &CompiledEffectGraph,
        primary: &[[f32; 4]],
        width: u32,
        height: u32,
        bindings: &[AuxiliaryFloatInput<'_>],
    ) -> Result<EffectFloatFrame, EffectFloatExecutionError> {
        let mut session = EffectExecutionSession::default();
        session.apply_compiled_rgba_f32_with_auxiliary(
            view(primary, width, height),
            compiled,
            0,
            bindings,
            &mut EffectProcessorControl::uncancelled(),
        )
    }

    fn assert_close(actual: &[[f32; 4]], expected: &[[f32; 4]], what: &str) {
        assert_eq!(actual.len(), expected.len(), "{what}: pixel count");
        for (index, (left, right)) in actual.iter().zip(expected).enumerate() {
            for channel in 0..4 {
                assert!(
                    (left[channel] - right[channel]).abs() <= 1.0e-5,
                    "{what}: pixel {index} channel {channel}: {} != {}",
                    left[channel],
                    right[channel],
                );
            }
        }
    }

    fn pattern(width: u32, height: u32, seed: f32) -> Vec<[f32; 4]> {
        (0..width * height)
            .map(|index| {
                let x = (index % width) as f32;
                let y = (index / width) as f32;
                [
                    (x * 0.37 + y * 0.11 + seed).fract().abs(),
                    (x * 0.19 + y * 0.53 + seed * 2.0).fract().abs(),
                    (x * 0.07 + y * 0.23 + seed * 3.0).fract().abs(),
                    (x * 0.61 + y * 0.29 + seed).fract().abs(),
                ]
            })
            .collect()
    }

    #[test]
    fn unbound_right_view_fails_closed_and_default_primary_needs_one_layer_slot() {
        let unbound = authored(&[]);
        match compile(&unbound) {
            Err(EffectGraphBuildError::InvalidAuthorState { effect_key, effect_id, reason }) => {
                assert_eq!(effect_key, "builtin.anaglyph_stereo");
                assert_eq!(effect_id, unbound.id);
                assert!(
                    reason.contains("右视图"),
                    "names the missing right view: {reason}"
                );
            }
            other => panic!("unbound right view must be an invalid author state: {other:?}"),
        }

        let right_asset = AssetId::new();
        let right_reference = reference(right_asset);
        let effect = authored(&[(
            "right_view_source",
            PropertyValue::VisualSource(right_reference),
        )]);
        let compiled = compile(&effect).expect("bound right view compiles");
        assert_eq!(compiled.auxiliary_inputs().len(), 1);
        assert_eq!(compiled.auxiliary_inputs()[0].role(), AuxiliaryRole::Layer);
        assert_eq!(
            compiled.auxiliary_inputs()[0].sampling(),
            AuxiliarySampling::new(
                crate::AuxiliaryCoordinateMapping::PrimaryGrid,
                crate::AuxiliaryFilter::Linear,
                crate::AuxiliaryOutOfBounds::Transparent,
            )
        );
        let declared = compiled.auxiliary_source_bindings().collect::<Vec<_>>();
        assert_eq!(declared.len(), 1);
        assert_eq!(declared[0].reference(), right_reference);
        assert_eq!(declared[0].slot(), compiled.auxiliary_inputs()[0].slot());
        let grade = grade_of(&compiled);
        assert_eq!(grade, AnaglyphStereoGrade::default_grade());
        let scratch = compiled
            .graph()
            .nodes
            .iter()
            .find_map(|node| match &node.kind {
                EffectGraphNodeKind::AuxiliaryEffect {
                    op: op @ EffectRenderOp::AnaglyphStereo { .. },
                    ..
                } => Some(crate::adjustment::render_op_f32_scratch_frames(op)),
                _ => None,
            })
            .expect("one anaglyph stereo node");
        assert_eq!(
            scratch, 1,
            "the source snapshot is one full frame of scratch"
        );
        let bounds = compiled
            .output_raster_bounds(EffectFrameExtent::new(7, 5))
            .expect("output bounds");
        assert_eq!(bounds.extent(), EffectFrameExtent::new(7, 5));
        assert_eq!(bounds.origin(), [0, 0]);
        // The default primary is the graph-local current output, so the one-map
        // spatial pass is admitted on the GPU with the right view as its slot.
        let pipeline = crate::lower_effect_graph_to_gpu_pipeline(&compiled)
            .expect("the default-primary anaglyph lowers to a GPU pipeline");
        assert!(
            matches!(
                pipeline.stages(),
                [crate::EffectGpuStage::Spatial {
                    pass: crate::EffectGpuSpatialPass::AnaglyphStereo {
                        external_slot: Some(_),
                        ..
                    },
                    ..
                }]
            ),
            "one auxiliary spatial stage: {:?}",
            pipeline.stages()
        );

        let width = 7;
        let height = 5;
        let primary = pattern(width, height, 0.13);
        let right = pattern(width, height, 0.57);
        let images = [(right_reference, right.as_slice())];
        let inputs = bindings(&compiled, &images, width, height);
        let output = render(&compiled, &primary, width, height, &inputs).expect("render");
        let expected =
            anaglyph_stereo_frame_f32(&primary, &right, width, height, &grade).expect("reference");
        assert_eq!(output.extent(), EffectFrameExtent::new(width, height));
        assert_close(
            output.pixels(),
            &expected,
            "graph default primary + external right",
        );
    }

    #[test]
    fn explicit_left_source_adds_a_second_slot_and_keeps_declaration_order() {
        let left_asset = AssetId::new();
        let right_asset = AssetId::new();
        let left_reference = reference(left_asset);
        let right_reference = reference(right_asset);
        let effect = authored(&[
            (
                "left_view_source",
                PropertyValue::VisualSource(left_reference),
            ),
            (
                "right_view_source",
                PropertyValue::VisualSource(right_reference),
            ),
            ("view_mode", PropertyValue::Enum("red_blue_lr".to_owned())),
            ("units", PropertyValue::Enum("percent_of_source".to_owned())),
            ("scene_convergence", PropertyValue::Float(1.5)),
            ("vertical_alignment", PropertyValue::Float(-0.75)),
            ("swap_left_right", PropertyValue::Bool(true)),
        ]);
        let compiled = compile(&effect).expect("both explicit sources compile");
        assert_eq!(compiled.auxiliary_inputs().len(), 2);
        let declared = compiled.auxiliary_source_bindings().collect::<Vec<_>>();
        assert_eq!(declared.len(), 2);
        assert_eq!(declared[0].reference(), left_reference);
        assert_eq!(declared[1].reference(), right_reference);
        assert_ne!(declared[0].slot(), declared[1].slot());
        assert!(compiled
            .auxiliary_inputs()
            .iter()
            .all(|spec| spec.role() == AuxiliaryRole::Layer));
        let grade = grade_of(&compiled);
        assert_eq!(grade.view_mode(), AnaglyphStereoViewMode::RedBlueLr);
        assert_eq!(grade.units(), AnaglyphStereoUnits::PercentOfSource);
        assert!(grade.swap_left_right());
        assert_eq!(grade.scene_convergence(), 1.5);
        assert_eq!(grade.vertical_alignment(), -0.75);
        assert_eq!(grade.balance(), 8.0);

        let width = 9;
        let height = 6;
        let left = pattern(width, height, 0.23);
        let right = pattern(width, height, 0.41);
        let ignored_primary = vec![[9.0, -3.0, 4.0, 0.5]; (width * height) as usize];
        let images = [
            (left_reference, left.as_slice()),
            (right_reference, right.as_slice()),
        ];
        let inputs = bindings(&compiled, &images, width, height);
        let output = render(&compiled, &ignored_primary, width, height, &inputs).expect("render");
        let expected =
            anaglyph_stereo_frame_f32(&left, &right, width, height, &grade).expect("reference");
        assert_close(output.pixels(), &expected, "explicit left + right sources");
        // A graph whose primary is an external input is not one linear primary
        // chain, so it stays a GPU-plan blocker and execution falls back to CPU.
        assert!(
            crate::lower_effect_graph_to_gpu_pipeline(&compiled).is_err(),
            "an explicit external primary must stay a GPU-plan blocker"
        );
    }

    #[test]
    fn unequal_auxiliary_extent_fails_closed_before_writing_the_primary() {
        let right_asset = AssetId::new();
        let right_reference = reference(right_asset);
        let effect = authored(&[(
            "right_view_source",
            PropertyValue::VisualSource(right_reference),
        )]);
        let compiled = compile(&effect).expect("compiles");
        let width = 5;
        let height = 4;
        let primary = pattern(width, height, 0.29);
        let small_right = pattern(3, 2, 0.61);
        let slot = compiled.auxiliary_inputs()[0].slot();
        let bad = [AuxiliaryFloatInput {
            slot,
            raster: AuxiliaryFloatFrame::new(
                view(&small_right, 3, 2),
                AuxiliaryPolicy::MATCH_PRIMARY,
            ),
        }];
        let error = render(&compiled, &primary, width, height, &bad)
            .expect_err("host rejects a mismatched MatchPrimary raster");
        assert!(
            matches!(error, EffectFloatExecutionError::AuxiliaryInput(_)),
            "unexpected error: {error:?}"
        );

        let grade = grade_of(&compiled);
        let mut untouched = primary.clone();
        let right_frame =
            AuxiliaryFloatFrame::new(view(&small_right, 3, 2), AuxiliaryPolicy::MATCH_PRIMARY);
        let applied = apply_anaglyph_stereo_auxiliary_controlled(
            &mut untouched,
            width,
            height,
            right_frame,
            &grade,
            &mut || Ok::<(), ()>(()),
        )
        .expect("kernel reports unsupported rather than writing");
        assert!(!applied);
        assert_eq!(untouched, primary, "the primary raster must stay untouched");
    }

    #[test]
    fn source_selection_does_not_change_pixel_identity_but_swap_does_and_render_is_pure() {
        let first_asset = AssetId::new();
        let second_asset = AssetId::new();
        let first = authored(&[(
            "right_view_source",
            PropertyValue::VisualSource(reference(first_asset)),
        )]);
        let second = authored(&[(
            "right_view_source",
            PropertyValue::VisualSource(reference(second_asset)),
        )]);
        let swapped = authored(&[
            (
                "right_view_source",
                PropertyValue::VisualSource(reference(first_asset)),
            ),
            ("swap_left_right", PropertyValue::Bool(true)),
        ]);
        let first_compiled = compile(&first).expect("first compiles");
        let first_again = compile(&first).expect("first compiles again");
        let second_compiled = compile(&second).expect("second compiles");
        let swapped_compiled = compile(&swapped).expect("swapped compiles");
        assert_eq!(
            first_compiled.semantic_fingerprint(),
            first_again.semantic_fingerprint(),
            "repeated evaluation is stable"
        );
        assert_eq!(
            first_compiled.semantic_fingerprint(),
            second_compiled.semantic_fingerprint(),
            "source selection belongs to host bindings, not pixel operations"
        );
        assert_ne!(
            first_compiled.semantic_fingerprint(),
            swapped_compiled.semantic_fingerprint(),
            "swap is part of the render grade identity"
        );
        let first_binding = first_compiled.auxiliary_source_bindings().next().unwrap();
        let second_binding = second_compiled.auxiliary_source_bindings().next().unwrap();
        assert_eq!(first_binding.reference(), reference(first_asset));
        assert_eq!(second_binding.reference(), reference(second_asset));
        assert_eq!(first_binding.slot(), second_binding.slot());

        let before = swapped.clone();
        let width = 6;
        let height = 4;
        let primary = pattern(width, height, 0.31);
        let right = pattern(width, height, 0.73);
        let images = [(reference(first_asset), right.as_slice())];
        let inputs = bindings(&swapped_compiled, &images, width, height);
        let output = render(&swapped_compiled, &primary, width, height, &inputs).expect("render");
        let expected = anaglyph_stereo_frame_f32(
            &primary,
            &right,
            width,
            height,
            &grade_of(&swapped_compiled),
        )
        .expect("reference");
        assert_close(output.pixels(), &expected, "swapped graph result");
        assert_eq!(swapped, before, "rendering must not mutate authored state");
    }

    #[test]
    fn unknown_view_mode_is_an_invalid_author_state() {
        let kind = EffectType::AnaglyphStereo;
        let mut effect = crate::instantiate_effect_node(kind.clone()).expect("instantiate");
        let view_mode = kind.parameter_id("view_mode").expect("view_mode parameter");
        let error = effect
            .set_static_value_by_parameter(
                &view_mode,
                PropertyValue::Enum("not_a_real_mode".to_owned()),
            )
            .expect_err("unknown enum key must be rejected");
        let text = format!("{error:?}");
        assert!(text.contains("not_a_real_mode"), "unexpected error: {text}");
        let balance = kind.parameter_id("balance").expect("balance parameter");
        assert!(
            effect
                .set_static_value_by_parameter(&balance, PropertyValue::Float(51.0))
                .is_err(),
            "balance above 50 must be rejected"
        );
    }

    #[test]
    fn render_op_hash_distinguishes_every_control() {
        use std::hash::Hasher;

        let digest = |grade| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            EffectRenderOp::AnaglyphStereo { grade }.hash_signature(&mut hasher);
            hasher.finish()
        };
        let base = AnaglyphStereoGrade::default_grade();
        assert_eq!(
            digest(base),
            digest(AnaglyphStereoGrade::default_grade()),
            "identical grades hash identically"
        );
        let variants = [
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::RedGreenLr,
                AnaglyphStereoUnits::Pixels,
                false,
                0.0,
                0.0,
                8.0,
            )
            .unwrap(),
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::StereoPair,
                AnaglyphStereoUnits::PercentOfSource,
                false,
                0.0,
                0.0,
                8.0,
            )
            .unwrap(),
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::StereoPair,
                AnaglyphStereoUnits::Pixels,
                true,
                0.0,
                0.0,
                8.0,
            )
            .unwrap(),
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::StereoPair,
                AnaglyphStereoUnits::Pixels,
                false,
                1.0,
                0.0,
                8.0,
            )
            .unwrap(),
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::StereoPair,
                AnaglyphStereoUnits::Pixels,
                false,
                0.0,
                1.0,
                8.0,
            )
            .unwrap(),
            AnaglyphStereoGrade::new(
                AnaglyphStereoViewMode::StereoPair,
                AnaglyphStereoUnits::Pixels,
                false,
                0.0,
                0.0,
                9.0,
            )
            .unwrap(),
        ];
        for variant in variants {
            assert_ne!(digest(base), digest(variant));
        }
        for (index, first) in variants.iter().enumerate() {
            for second in &variants[index + 1..] {
                assert_ne!(digest(*first), digest(*second));
            }
        }
    }
}
