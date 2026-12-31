use std::sync::Arc;

use mondrian_core::automation::{ParameterEnumOption, PropertyBag, PropertyValue};

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectGraphBuilder,
};
use crate::clean_plate::{
    CleanPlateAlignmentMode, CleanPlateGrade, CleanPlateSampling, CLEAN_PLATE_MAX_REFERENCES,
};
use crate::EffectType;

const GROUP: &str = "清洁板";
const DEFAULT_COUNT: i64 = 30;
const SAMPLING: [(&str, &str, CleanPlateSampling); 3] = [
    ("median", "中值", CleanPlateSampling::Median),
    ("average", "平均", CleanPlateSampling::Average),
    ("maximum", "最大值", CleanPlateSampling::Maximum),
];
const ALIGNMENT: [(&str, &str, CleanPlateAlignmentMode); 3] = [
    ("stable", "稳定", CleanPlateAlignmentMode::Stable),
    ("frozen", "冻结", CleanPlateAlignmentMode::Frozen),
    ("following", "跟随", CleanPlateAlignmentMode::Following),
];

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    define_builtin_property(
        properties,
        kind,
        "reference_count",
        GROUP,
        "参考帧数",
        PropertyValue::Int(DEFAULT_COUNT),
        Some(1.0),
        Some(CLEAN_PLATE_MAX_REFERENCES as f64),
        Some(1.0),
    );
    define_reduction(properties, kind, GROUP);
    define_builtin_property(
        properties,
        kind,
        "edge_extension",
        GROUP,
        "边界扩展",
        PropertyValue::Float(0.0),
        Some(0.0),
        Some(100.0),
        Some(0.1),
    );
}

pub(super) fn define_reduction(properties: &mut PropertyBag, kind: &EffectType, group: &str) {
    define_builtin_enum_property(
        properties,
        kind,
        "sampling",
        group,
        "取样方式",
        SAMPLING[0].0,
        SAMPLING
            .iter()
            .map(|&(key, label, _)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!(
                        "mondrian.effect.{}.sampling.{key}",
                        kind.property_namespace()
                    ),
                )
            })
            .collect(),
    );
    define_builtin_enum_property(
        properties,
        kind,
        "alignment",
        group,
        "对齐模式",
        ALIGNMENT[0].0,
        ALIGNMENT
            .iter()
            .map(|&(key, label, _)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.clean_plate.alignment.{key}"),
                )
            })
            .collect(),
    );
}

/// Both plate consumers must resolve one validated window and alignment
/// policy before lowering. The removal matte never drives camera motion.
pub(super) fn plate_evaluator(
    kind: &EffectType,
) -> impl Fn(
    &crate::EffectNode,
    mondrian_core::TimelineTime,
) -> Result<CleanPlateGrade, EffectGraphBuildError>
       + use<> {
    let [count, sampling, alignment, edge] =
        ["reference_count", "sampling", "alignment", "edge_extension"]
            .map(|key| builtin_parameter_id(kind, key));
    move |effect, time| {
        let invalid = |reason: String| EffectGraphBuildError::InvalidAuthorState {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            reason,
        };
        let Some(PropertyValue::Int(count)) = effect.evaluate_parameter(&count, time) else {
            return Err(invalid(
                "Clean Plate reference count must be an integer".into(),
            ));
        };
        let count = usize::try_from(count)
            .map_err(|_| invalid("Clean Plate reference count must be positive".into()))?;
        let selected = effect.evaluate_enum_parameter(&sampling, time);
        let sampling = SAMPLING
            .iter()
            .find(|&&(key, _, _)| Some(key) == selected.as_deref())
            .map(|&(_, _, value)| value)
            .ok_or_else(|| invalid("unknown Clean Plate sampling method".into()))?;
        let selected = effect.evaluate_enum_parameter(&alignment, time);
        let alignment = ALIGNMENT
            .iter()
            .find(|&&(key, _, _)| Some(key) == selected.as_deref())
            .map(|&(_, _, value)| value)
            .ok_or_else(|| invalid("unknown Clean Plate alignment mode".into()))?;
        let Some(PropertyValue::Float(edge)) = effect.evaluate_parameter(&edge, time) else {
            return Err(invalid("Clean Plate edge extension must be numeric".into()));
        };
        CleanPlateGrade::new(count, sampling, alignment, edge)
            .map_err(|error| invalid(error.to_string()))
    }
}

pub(super) fn graph_builder(kind: &EffectType) -> EffectGraphBuilder {
    let evaluate = plate_evaluator(kind);
    Arc::new(move |effect, context, graph| {
        graph.append_clean_plate(evaluate(effect, context.time)?)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile_clip_effect_graph, instantiate_effect_node, lower_effect_graph_to_gpu_pipeline,
        AuxiliaryFloatFrame, AuxiliaryFloatInput, AuxiliaryPolicy, AuxiliaryRole,
        CompiledEffectGraph, EffectColorDomain, EffectExecutionError, EffectExecutionSession,
        EffectFloatExecutionError, EffectFloatFrameView, EffectFrameExtent, EffectGpuSpatialPass,
        EffectGpuStage, EffectProcessorControl, EffectTemporalInputExtent, EffectValueFormat,
        EffectWorkingPrecision,
    };
    use mondrian_core::{ColorFrameAlpha, ImageSampling, TimelineTime, WorkingColorSpace};

    fn compile(values: &[(&str, PropertyValue)]) -> Arc<CompiledEffectGraph> {
        let kind = EffectType::CleanPlate;
        let mut effect = instantiate_effect_node(kind.clone()).unwrap();
        assert_eq!(effect.properties.iter().count(), 4);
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
    fn clean_plate_graph_owns_one_reduction_slot_and_no_primary_history() {
        let default = compile(&[]);
        let [spec] = default.auxiliary_inputs() else {
            panic!("expected one plate slot")
        };
        let (stage, grade) = default.clean_plate_binding(spec.slot()).unwrap();
        assert_eq!(stage.stage_index(), 0);
        assert_eq!(spec.role(), AuxiliaryRole::Layer);
        assert_eq!(grade.count(), 30);
        assert_eq!(grade.sampling(), CleanPlateSampling::Median);
        assert_eq!(grade.alignment(), CleanPlateAlignmentMode::Stable);
        assert_eq!(grade.edge_extension(), 0.0);
        assert_eq!(
            default.primary_temporal_input_extent().unwrap(),
            EffectTemporalInputExtent::CURRENT_FRAME,
        );
        assert!(!default.requires_primary_temporal_execution());
        assert!(matches!(
            default.execution_envelope().admit_current_frame_input(),
            Err(crate::EffectExecutionAdmissionError::TemporalInputRequired { .. })
        ));
        default.admit_resolved_frame_input().unwrap();
        default.admit_interactive_preview_image_graph().unwrap();
        assert!(default.input_history_binding(spec.slot()).is_none());
        assert!(default.auxiliary_source_binding(spec.slot()).is_none());

        let variants = [
            ("reference_count", PropertyValue::Int(200)),
            ("sampling", PropertyValue::Enum("maximum".into())),
            ("alignment", PropertyValue::Enum("following".into())),
            ("edge_extension", PropertyValue::Float(43.0)),
        ];
        for variant in variants {
            let changed = compile(&[variant]);
            assert_ne!(
                changed.semantic_fingerprint(),
                default.semantic_fingerprint()
            );
            assert_eq!(changed.auxiliary_inputs().len(), 1);
        }
        let pipeline = lower_effect_graph_to_gpu_pipeline(&default).unwrap();
        assert!(matches!(
            pipeline.stages(),
            [EffectGpuStage::Spatial {
                pass: EffectGpuSpatialPass::SetChannels { external_slot: Some(slot), .. },
                ..
            }] if *slot == spec.slot(),
        ));
    }

    #[test]
    fn clean_plate_graph_copies_coverage_and_hdr_and_refuses_an_absent_plate() {
        let graph = compile(&[("alignment", PropertyValue::Enum("frozen".into()))]);
        let format = EffectValueFormat::new(
            EffectWorkingPrecision::Float32,
            EffectColorDomain::SceneLinearRgb,
            ColorFrameAlpha::StraightCoverage,
        );
        let extent = EffectFrameExtent::new(2, 2);
        let sampling = ImageSampling::UNIT_SQUARE;
        let source =
            EffectFloatFrameView::new(extent, format, sampling, &[[0.8, 0.2, 0.1, 1.0]; 4]);
        let plate = [
            [1.7, -0.4, 0.1, 0.25],
            [0.0; 4],
            [4.0, 1.5, 0.7, 1.0],
            [0.1, 0.2, 0.3, 0.6],
        ];
        let plate_frame = EffectFloatFrameView::new(extent, format, sampling, &plate);
        let slot = graph.auxiliary_inputs()[0].slot();
        let mut session = EffectExecutionSession::default();
        let mut control = EffectProcessorControl::uncancelled();
        assert!(matches!(
            session.apply_compiled_rgba_f32_with_auxiliary(source, &graph, 0, &[], &mut control),
            Err(EffectFloatExecutionError::AuxiliaryInput(
                EffectExecutionError::AuxiliaryFrameMissing { slot: missing },
            )) if missing == slot
        ));
        let bound = AuxiliaryFloatInput {
            slot,
            raster: AuxiliaryFloatFrame::new(plate_frame, AuxiliaryPolicy::MATCH_PRIMARY),
        };
        let result = session
            .apply_compiled_rgba_f32_with_auxiliary(source, &graph, 0, &[bound], &mut control)
            .unwrap();
        assert_eq!(result.pixels(), plate);
    }
}
