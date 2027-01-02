//! Built-in Clip stabilization controls and prepared evaluation.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectResourceRecovery, PreparedEffectEvaluator,
};
use crate::stabilization::{
    StabilizationError, StabilizationFraming, StabilizationMethod, StabilizationMotion,
    StabilizationRecord, StabilizationReplay, StabilizationWarp,
};
use crate::tracking::rolling::ScanDirection;
use crate::{EffectNode, EffectRenderOp, EffectType};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    TimelineTime,
};
use std::sync::Arc;

const GROUP: &str = "画面稳定器";
const DEFAULT_SMOOTHNESS: f32 = 50.0;
const DEFAULT_MAX_ZOOM: f32 = 150.0;
const DEFAULT_SAFE_MARGIN: f32 = 0.0;
const DEFAULT_CROP_BALANCE: f32 = 50.0;
const DEFAULT_ADDITIONAL_ZOOM: f32 = 100.0;
const DEFAULT_READOUT: f32 = 0.0;
const DEFAULT_HISTORY: f32 = 0.5;
const DEFAULT_FEATHER: f32 = 10.;

// Negative offset, rounded to the same microsecond grid for authoring
// and host range capture. The individual reads still use exact Clip times.
pub(crate) fn history_limit(effect: &EffectNode) -> TimelineTime {
    let id = |key| builtin_parameter_id(&EffectType::Stabilizer, key);
    if effect.evaluate_enum_parameter(&id("framing"), TimelineTime::ZERO).as_deref()
        != Some("temporal_fill")
    {
        return TimelineTime::ZERO;
    }
    let seconds =
        effect.evaluate_f32_parameter(&id("fill_history"), TimelineTime::ZERO, DEFAULT_HISTORY);
    TimelineTime::new(
        -(f64::from(seconds.clamp(0., 999.)) * 1_000_000.).round() as i64,
        1_000_000,
    )
    .expect("bounded history")
}

pub(crate) fn local_strength(effect: &EffectNode) -> f32 {
    effect.evaluate_f32_parameter(
        &builtin_parameter_id(&EffectType::Stabilizer, "local_strength"),
        TimelineTime::ZERO,
        0.,
    ) / 100.
}

impl StabilizationMethod {
    /// Read only the static selection that changes source measurements.
    pub fn from_effect(effect: &EffectNode) -> Result<Self, StabilizationError> {
        let id = builtin_parameter_id(&EffectType::Stabilizer, "method");
        match effect.evaluate_enum_parameter(&id, TimelineTime::ZERO).as_deref() {
            Some("translation") => Ok(Self::Translation),
            Some("similarity") => Ok(Self::Similarity),
            Some("perspective") => Ok(Self::Perspective),
            _ => Err(StabilizationError::InvalidControls),
        }
    }
}

pub(super) fn define_properties(properties: &mut PropertyBag) {
    for (key, label, options) in [
        (
            "method",
            "稳定方法",
            &[
                ("translation", "平移"),
                ("similarity", "平移、旋转和缩放"),
                ("perspective", "透视"),
            ][..],
        ),
        (
            "result",
            "结果",
            &[("smooth", "平滑运动"), ("lock", "锁定画面")][..],
        ),
        (
            "framing",
            "取景",
            &[
                ("auto_zoom", "自动缩放"),
                ("show_edges", "显示空边"),
                ("temporal_fill", "跨帧补边"),
            ][..],
        ),
        (
            "scan_direction",
            "滚动快门扫描方向",
            &[
                ("down", "从上到下"),
                ("up", "从下到上"),
                ("right", "从左到右"),
                ("left", "从右到左"),
            ][..],
        ),
    ] {
        define_builtin_enum_property(
            properties,
            &EffectType::Stabilizer,
            key,
            GROUP,
            label,
            options[0].0,
            options
                .iter()
                .copied()
                .map(|(option, name)| {
                    ParameterEnumOption::new(
                        option,
                        name,
                        format!("mondrian.effect.stabilizer.{key}.{option}"),
                    )
                })
                .collect(),
        );
    }
    define_builtin_property(
        properties,
        &EffectType::Stabilizer,
        "preserve_scale",
        GROUP,
        "保留拍摄缩放",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    for (key, label, default, min, max) in [
        ("smoothness", "平滑度", DEFAULT_SMOOTHNESS, 0.0, 1000.0),
        ("readout", "滚动快门读出占比", DEFAULT_READOUT, 0., 100.),
        ("local_strength", "局部形变校正", 0., 0., 100.),
        ("fill_history", "补边回看时长", DEFAULT_HISTORY, 0., 999.),
        ("fill_feather", "补边羽化", DEFAULT_FEATHER, 0., 999.),
        ("max_zoom", "最大缩放", DEFAULT_MAX_ZOOM, 100.0, 10_000.0),
        (
            "action_safe_margin",
            "动作安全边距",
            DEFAULT_SAFE_MARGIN,
            0.,
            100.,
        ),
        (
            "crop_balance",
            "更少裁剪 ↔ 更多平滑",
            DEFAULT_CROP_BALANCE,
            0.,
            100.,
        ),
        (
            "additional_zoom",
            "其他缩放",
            DEFAULT_ADDITIONAL_ZOOM,
            0.0,
            10_000.0,
        ),
    ] {
        define_builtin_property(
            properties,
            &EffectType::Stabilizer,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            Some(min),
            Some(max),
            Some(0.1),
        );
    }
}

fn invalid(effect: &EffectNode, reason: impl ToString) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.to_string(),
    }
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    StabilizationMethod::from_effect(effect).map_err(|error| invalid(effect, error))?;
    let Some(PropertyValue::Bool(preserve_scale)) = effect.evaluate_parameter(
        &builtin_parameter_id(&EffectType::Stabilizer, "preserve_scale"),
        TimelineTime::ZERO,
    ) else {
        return Err(invalid(effect, "invalid scale preservation"));
    };
    let record = StabilizationRecord::from_effect(effect)
        .map_err(|error| invalid(effect, error))?
        .ok_or_else(|| EffectGraphBuildError::ResourceUnavailable {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            parameter_id: builtin_parameter_id(&EffectType::Stabilizer, "method"),
            recovery: EffectResourceRecovery::AuthorEdit,
            reason: "this Clip needs stabilization analysis".to_owned(),
        })?;
    let option = |key| {
        let id = builtin_parameter_id(&EffectType::Stabilizer, key);
        effect.evaluate_enum_parameter(&id, TimelineTime::ZERO)
    };
    let percent = |key, default| {
        let id = builtin_parameter_id(&EffectType::Stabilizer, key);
        f64::from(effect.evaluate_f32_parameter(&id, TimelineTime::ZERO, default)) / 100.0
    };
    let motion = match option("result").as_deref() {
        Some("lock") => StabilizationMotion::Lock,
        Some("smooth") | None => StabilizationMotion::Smooth {
            radius_seconds: percent("smoothness", DEFAULT_SMOOTHNESS),
        },
        _ => return Err(invalid(effect, "invalid stabilization result")),
    };
    let framing = match option("framing").as_deref() {
        Some("show_edges" | "temporal_fill") => StabilizationFraming::ExposeEdges,
        Some("auto_zoom") | None => StabilizationFraming::AutoZoom {
            max_scale: percent("max_zoom", DEFAULT_MAX_ZOOM),
            action_safe_margin: percent("action_safe_margin", DEFAULT_SAFE_MARGIN),
            crop_balance: percent("crop_balance", DEFAULT_CROP_BALANCE),
        },
        _ => return Err(invalid(effect, "invalid stabilization framing")),
    };
    let direction = match option("scan_direction").as_deref() {
        Some("down") => ScanDirection::TopToBottom,
        Some("up") => ScanDirection::BottomToTop,
        Some("right") => ScanDirection::LeftToRight,
        Some("left") => ScanDirection::RightToLeft,
        _ => return Err(invalid(effect, "invalid sensor scan direction")),
    };
    let replay = StabilizationReplay {
        motion,
        framing,
        additional_scale: percent("additional_zoom", DEFAULT_ADDITIONAL_ZOOM),
        preserve_scale,
        readout: percent("readout", DEFAULT_READOUT),
        direction,
    };
    let path = record
        .prepare_replay(replay, || false)
        .map_err(|error| invalid(effect, error))?;
    let retained = path.retained_bytes_estimate();
    let limit = history_limit(effect);
    let strength = local_strength(effect);
    let feather = effect.evaluate_f32_parameter(
        &builtin_parameter_id(&EffectType::Stabilizer, "fill_feather"),
        TimelineTime::ZERO,
        DEFAULT_FEATHER,
    );
    let source = record.source();
    let (start, end) = record.analysis().analysis_interval();
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            // Prepared graph topology is probed at zero, even for a trimmed
            // Clip whose first author time is later. The host checks coverage
            // before using any frame of its actual visible interval.
            let time =
                if context.time == TimelineTime::ZERO && !(start..end).contains(&context.time) {
                    start
                } else {
                    context.time
                };
            let warp = path
                .view_at(time)
                .and_then(StabilizationWarp::new)
                .map_err(|error| invalid(effect, error))?;
            let warp = warp.with_source(source);
            let earliest = context
                .frame_context
                .map_or(start, |frame| frame.available_range().start.max(start));
            if let Some(grade) = path.reproject(&warp, time, earliest, limit, strength, feather) {
                let history = grade
                    .history_offset()
                    .map(|offset| {
                        graph.append_effect_input_history(
                            crate::EffectValueFormat::new(
                                crate::EffectWorkingPrecision::Float32,
                                crate::EffectColorDomain::SceneLinearRgb,
                                mondrian_core::ColorFrameAlpha::StraightCoverage,
                            ),
                            offset,
                        )
                    })
                    .transpose()?;
                graph.append_multi_source(
                    crate::MultiSourceEffect::Stabilization(Arc::new(grade)),
                    [history],
                );
            } else {
                graph.append_unary(EffectRenderOp::StabilizationWarp { warp });
            }
            Ok(())
        }))
        .with_retained_resource_bytes(retained),
    )
}
