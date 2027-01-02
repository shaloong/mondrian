//! Author time mapping for held, blended and motion-compensated retiming.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property, EffectEvalContext,
    EffectGraphBuildError, PreparedEffectEvaluator,
};
use crate::motion_window::FlowView;
use crate::{EffectGraphBuilderState, EffectNode, EffectRenderOp, EffectType};
use mondrian_core::{
    automation::{
        AutomationQueryTime, ParameterEnumOption, PreparedPropertyQuery, PropertyBag, PropertyValue,
    },
    FramePosition, FrameRounding, Rational, TimeScale, TimelineTime,
};
use std::sync::Arc;

const GROUP: &str = "时间扭曲";
const DEFAULT_SPEED: f32 = 50.0;
const RANGE: f64 = 5000.0;
const WEIGHTS: [(&str, &str, f32); 3] = [
    ("red_weight", "红色权重", 29.9),
    ("green_weight", "绿色权重", 58.7),
    ("blue_weight", "蓝色权重", 11.44),
];

pub(super) fn define_properties(properties: &mut PropertyBag) {
    for (key, label) in [("warp_source", "变形图层"), ("mask_source", "运动遮罩图层")] {
        define_builtin_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            PropertyValue::VisualSource(mondrian_core::VisualSourceReference::Unbound),
            None,
            None,
            None,
        );
    }
    for (key, label, default, options) in [
        (
            "mask_channel",
            "运动遮罩通道",
            "alpha",
            &[
                ("alpha", "Alpha"),
                ("red", "红色"),
                ("green", "绿色"),
                ("blue", "蓝色"),
                ("luma", "亮度"),
            ][..],
        ),
        (
            "method",
            "方法",
            "frame_mix",
            &[
                ("whole_frames", "整帧保持"),
                ("frame_mix", "帧混合"),
                ("pixel_motion", "像素运动"),
            ][..],
        ),
        (
            "flow_view",
            "光流显示",
            "result",
            &[
                ("result", "结果"),
                ("forward", "正向运动"),
                ("backward", "反向运动"),
                ("confidence", "正向置信度"),
            ][..],
        ),
        (
            "adjust_by",
            "调整时间方式",
            "speed",
            &[("speed", "速度"), ("source_frame", "源帧")][..],
        ),
    ] {
        define_builtin_enum_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            default,
            options
                .iter()
                .copied()
                .map(|(option, name)| {
                    ParameterEnumOption::new(
                        option,
                        name,
                        format!("mondrian.effect.timewarp.{key}.{option}"),
                    )
                })
                .collect(),
        );
    }
    for (key, label, default) in [
        ("speed", "速度", DEFAULT_SPEED),
        ("source_frame", "源帧", 0.0),
    ] {
        define_builtin_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            Some(-RANGE),
            Some(RANGE),
            Some(0.01),
        );
    }
    super::flow::define(properties, &EffectType::Timewarp, GROUP);
    for (key, label, v) in [
        ("warp_left", "左侧", 0.),
        ("warp_right", "右侧", 100.),
        ("warp_bottom", "底部", 0.),
        ("warp_top", "顶部", 100.),
        ("error_threshold", "往返误差阈值", 1.),
    ] {
        define_builtin_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            PropertyValue::Float(v),
            Some(0.),
            Some(100.),
            Some(0.01),
        );
    }
    define_builtin_property(
        properties,
        &EffectType::Timewarp,
        "adapt_brightness",
        GROUP,
        "适应亮度变化",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    define_builtin_property(
        properties,
        &EffectType::Timewarp,
        "one_sided",
        GROUP,
        "仅从起始帧变形",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    define_builtin_enum_property(
        properties,
        &EffectType::Timewarp,
        "warp_filter",
        GROUP,
        "变形过滤",
        "linear",
        [("linear", "双线性"), ("nearest", "最近邻")]
            .into_iter()
            .map(|(key, label)| {
                ParameterEnumOption::new(
                    key,
                    label,
                    format!("mondrian.effect.timewarp.warp_filter.{key}"),
                )
            })
            .collect(),
    );
    for (key, label, value, lo, hi, step) in [
        (
            "block_size",
            "匹配块大小",
            PropertyValue::Int(6),
            4.,
            1000.,
            1.,
        ),
        (
            "global_smoothing",
            "全局平滑度",
            PropertyValue::Float(500.),
            -5000.,
            5000.,
            1.,
        ),
        (
            "local_smoothing",
            "局部平滑度",
            PropertyValue::Float(500.),
            -5000.,
            5000.,
            1.,
        ),
        (
            "smoothing_iterations",
            "平滑迭代",
            PropertyValue::Int(5),
            1.,
            300.,
            1.,
        ),
        (
            "shutter_control",
            "快门控制（1 居中，2 尾随）",
            PropertyValue::Int(2),
            1.,
            2.,
            1.,
        ),
        (
            "shutter_angle",
            "快门角度",
            PropertyValue::Float(180.),
            0.,
            5000.,
            0.1,
        ),
        (
            "shutter_phase",
            "快门相位",
            PropertyValue::Float(0.),
            -5000.,
            5000.,
            0.1,
        ),
        (
            "shutter_samples",
            "快门采样",
            PropertyValue::Int(5),
            1.,
            1000.,
            1.,
        ),
    ] {
        define_builtin_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            value,
            Some(lo),
            Some(hi),
            Some(step),
        );
    }
    define_builtin_property(
        properties,
        &EffectType::Timewarp,
        "motion_blur",
        GROUP,
        "启用运动模糊",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    for (key, label, default) in WEIGHTS {
        define_builtin_property(
            properties,
            &EffectType::Timewarp,
            key,
            GROUP,
            label,
            PropertyValue::Float(default),
            Some(0.),
            Some(100.),
            Some(0.01),
        );
    }
    define_builtin_property(
        properties,
        &EffectType::Timewarp,
        "vector_detail",
        GROUP,
        "矢量详细信息",
        PropertyValue::Int(20),
        Some(5.),
        Some(100.),
        Some(1.),
    );
}

fn invalid(effect: &EffectNode, reason: impl ToString) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: effect.effect_type.key(),
        effect_id: effect.id,
        reason: reason.to_string(),
    }
}

#[derive(Clone, Copy)]
enum Method {
    Hold,
    Mix,
    Motion(crate::dense_flow::FlowAlgorithm, FlowView),
}
impl Method {
    fn diagnostic(self) -> bool {
        matches!(self, Self::Motion(_, view) if view != FlowView::Result)
    }
}

pub(crate) fn layer_references(
    effect: &EffectNode,
) -> impl Iterator<Item = mondrian_core::VisualSourceReference> + '_ {
    ["warp_source", "mask_source"]
        .into_iter()
        .filter_map(|key| {
            effect
                .evaluate_visual_source_parameter(&builtin_parameter_id(&EffectType::Timewarp, key))
        })
        .filter(|v| *v != mondrian_core::VisualSourceReference::Unbound)
}

fn guided(effect: &EffectNode, method: Method) -> bool {
    matches!(method, Method::Motion(_, FlowView::Result))
        && layer_references(effect).next().is_some()
}

pub(crate) fn uses_layers(effect: &EffectNode) -> bool {
    selection(effect).is_ok_and(|(method, _)| guided(effect, method))
}

pub(crate) fn requires_full_frame(effect: &EffectNode) -> bool {
    let id = builtin_parameter_id(&EffectType::Timewarp, "method");
    let blur = builtin_parameter_id(&EffectType::Timewarp, "motion_blur");
    effect.evaluate_enum_parameter(&id, TimelineTime::ZERO).as_deref() == Some("pixel_motion")
        || crate::auto_correct::parameter_is_animated(effect, &blur)
        || matches!(
            effect.evaluate_parameter(&blur, TimelineTime::ZERO),
            Some(PropertyValue::Bool(true))
        )
}

fn warp_policy(
    view: FlowView,
    effect: &EffectNode,
    time: TimelineTime,
) -> Result<crate::motion_window::WarpPolicy, EffectGraphBuildError> {
    let id = |key| builtin_parameter_id(&EffectType::Timewarp, key);
    let scalar = |key| match effect.evaluate_parameter(&id(key), time) {
        Some(PropertyValue::Float(v)) if (0.0..=100.).contains(&v) => Ok(v),
        _ => Err(invalid(effect, format!("invalid retime control {key}"))),
    };
    let bounds = [
        scalar("warp_left")?,
        scalar("warp_bottom")?,
        scalar("warp_right")?,
        scalar("warp_top")?,
    ];
    let Some(PropertyValue::Bool(one_sided)) = effect.evaluate_parameter(&id("one_sided"), time)
    else {
        return Err(invalid(effect, "invalid projection direction"));
    };
    let nearest = match effect.evaluate_enum_parameter(&id("warp_filter"), time).as_deref() {
        Some("linear") => false,
        Some("nearest") => true,
        _ => return Err(invalid(effect, "unknown warp filter")),
    };
    let Some(PropertyValue::Bool(compensate)) =
        effect.evaluate_parameter(&id("adapt_brightness"), time)
    else {
        return Err(invalid(effect, "invalid brightness adaptation"));
    };
    let support = u16::try_from(integer(effect, time, "block_size", 6)?)
        .ok()
        .and_then(|v| crate::dense_flow::MatchSupport::new(v, compensate))
        .ok_or_else(|| invalid(effect, "invalid motion block size"))?;
    Ok(crate::motion_window::WarpPolicy {
        view,
        support,
        bounds,
        error_pixels: scalar("error_threshold")?,
        one_sided,
        nearest,
    })
}

fn integer(
    effect: &EffectNode,
    time: TimelineTime,
    key: &str,
    default: i64,
) -> Result<i64, EffectGraphBuildError> {
    let id = builtin_parameter_id(&EffectType::Timewarp, key);
    match effect.evaluate_parameter(&id, time) {
        Some(PropertyValue::Int(v)) => Ok(v),
        None => Ok(default),
        _ => Err(invalid(effect, format!("expected integer {key}"))),
    }
}

#[derive(Clone, Copy)]
struct Exposure {
    samples: i64,
    angle: f64,
    control: i64,
    phase: f64,
}

impl Exposure {
    fn read(
        effect: &EffectNode,
        time: TimelineTime,
        method: Method,
    ) -> Result<Self, EffectGraphBuildError> {
        let id = |key| builtin_parameter_id(&EffectType::Timewarp, key);
        let instant = Self { samples: 1, angle: 0., control: 1, phase: 0. };
        // A diagnostic shows one physical displacement field. Mixing fields
        // over a shutter would obscure direction changes and confidence.
        if method.diagnostic() {
            return Ok(instant);
        }
        match effect.evaluate_parameter(&id("motion_blur"), time) {
            None | Some(PropertyValue::Bool(false)) => return Ok(instant),
            Some(PropertyValue::Bool(true)) => {}
            _ => return Err(invalid(effect, "invalid motion blur toggle")),
        }
        let angle = f64::from(effect.evaluate_f32_parameter(&id("shutter_angle"), time, 180.));
        let phase = f64::from(effect.evaluate_f32_parameter(&id("shutter_phase"), time, 0.));
        let samples = integer(effect, time, "shutter_samples", 5)?;
        let control = integer(effect, time, "shutter_control", 2)?;
        if !(1..=1000).contains(&samples)
            || !(1..=2).contains(&control)
            || !(0.0..=5000.).contains(&angle)
            || !(-5000.0..=5000.).contains(&phase)
        {
            return Err(invalid(effect, "invalid timewarp shutter"));
        }
        // A one-tap trailing shutter still samples its midpoint.
        if angle == 0. {
            return Ok(Self { phase, ..instant });
        }
        Ok(Self { samples, angle, control, phase })
    }

    /// Midpoint quadrature on the output grid. Positive phase moves the
    /// exposure forward in output time, including during reverse retiming.
    fn offset(self, i: i64) -> f64 {
        self.phase / 360.
            + self.angle * (2 * i + 1 - self.control * self.samples) as f64
                / (720. * self.samples as f64)
    }
}

fn selection(effect: &EffectNode) -> Result<(Method, bool), EffectGraphBuildError> {
    let option = |key| {
        let id = builtin_parameter_id(&EffectType::Timewarp, key);
        effect.evaluate_enum_parameter(&id, TimelineTime::ZERO)
    };
    let method = match option("method").as_deref() {
        Some("whole_frames") => Method::Hold,
        Some("frame_mix") | None => Method::Mix,
        Some("pixel_motion") => Method::Motion(
            super::flow::algorithm(effect)?,
            match option("flow_view").as_deref() {
                Some("result") => FlowView::Result,
                Some("forward") => FlowView::Forward,
                Some("backward") => FlowView::Backward,
                Some("confidence") => FlowView::Confidence,
                _ => return Err(invalid(effect, "invalid optical flow display")),
            },
        ),
        _ => return Err(invalid(effect, "invalid Timewarp interpolation method")),
    };
    let use_speed = match option("adjust_by").as_deref() {
        Some("speed") | None => true,
        Some("source_frame") => false,
        _ => return Err(invalid(effect, "invalid Timewarp time adjustment")),
    };
    Ok((method, use_speed))
}

/// Project a closed output interval onto the entering owner grid. Static
/// speed is monotone even in reverse. A varying speed can turn inside the
/// interval, so use the finite grid as an audit bound, never as pixel demand.
pub(crate) fn source_window(
    effect: &EffectNode,
    frame: crate::EffectFrameContext,
    selected: Option<(TimelineTime, TimelineTime)>,
) -> Result<Option<(TimelineTime, TimelineTime)>, EffectGraphBuildError> {
    let (method, use_speed) = selection(effect)?;
    let id = builtin_parameter_id(
        &EffectType::Timewarp,
        if use_speed { "speed" } else { "source_frame" },
    );
    let animated = crate::auto_correct::parameter_is_animated(effect, &id)
        || [
            "motion_blur",
            "shutter_angle",
            "shutter_phase",
            "shutter_control",
            "shutter_samples",
        ]
        .into_iter()
        .any(|key| {
            crate::auto_correct::parameter_is_animated(
                effect,
                &builtin_parameter_id(&EffectType::Timewarp, key),
            )
        });
    let shutter = Exposure::read(effect, TimelineTime::ZERO, method)?;
    let value = effect.evaluate_f32_parameter(
        &id,
        TimelineTime::ZERO,
        if use_speed { DEFAULT_SPEED } else { 0. },
    );
    if use_speed
        && !method.diagnostic()
        && !guided(effect, method)
        && !animated
        && value == 100.
        && shutter.samples == 1
        && shutter.offset(0) == 0.
    {
        return Ok(None);
    }
    let grid = frame.available_range();
    let (first, last) = selected.unwrap_or((grid.start, grid.start));
    let project = |time, offset| {
        let position = if use_speed {
            source_position_from_speed(effect, frame, time, None, value, offset)?
        } else {
            f64::from(value)
        };
        let (lower, upper, _) = source_samples(effect, frame, position, method)?;
        Ok::<_, EffectGraphBuildError>((lower, upper.unwrap_or(lower)))
    };
    if animated || (selected.is_none() && use_speed) {
        let fps = frame.frame_rate();
        let n = last_frame(grid.duration, fps).map_err(|error| invalid(effect, error))?;
        let end = TimelineTime::from_frame_position(FramePosition::new(
            n,
            Rational::new(fps.den, fps.num),
        ))
        .and_then(|delta| grid.start.checked_add(delta))
        .map_err(|error| invalid(effect, error))?;
        return Ok(Some((grid.start, end)));
    }
    let a = project(first, shutter.offset(0))?;
    let b = if use_speed {
        project(last, shutter.offset(shutter.samples - 1))?
    } else {
        a
    };
    Ok(Some((a.0.min(b.0), a.1.max(b.1))))
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    let (method, use_speed) = selection(effect)?;
    let speed = builtin_parameter_id(&EffectType::Timewarp, "speed");
    let source_frame = builtin_parameter_id(&EffectType::Timewarp, "source_frame");
    let animated_id = if use_speed { &speed } else { &source_frame };
    let curve = effect
        .properties
        .iter()
        .find_map(|(_, property)| {
            (property.descriptor.parameter_id() == animated_id
                && property.is_enabled()
                && property.is_animated())
            .then_some(property)
        })
        .map(|property| PreparedPropertyQuery::prepare(property, TimeScale::ONE))
        .transpose()
        .map_err(|error| invalid(effect, error))?;
    let retained_bytes = curve.as_ref().map_or(0, PreparedPropertyQuery::retained_bytes_estimate);
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let exposure = Exposure::read(effect, context.time, method)?;
            let constant = effect.evaluate_f32_parameter(&speed, context.time, DEFAULT_SPEED);
            if use_speed
                && curve.is_none()
                && !method.diagnostic()
                && !guided(effect, method)
                && constant == 100.0
                && exposure.samples == 1
                && exposure.offset(0) == 0.
            {
                return Ok(());
            }
            let frame = context
                .frame_context
                .ok_or_else(|| invalid(effect, "Timewarp requires an owner frame grid"))?;
            let source = effect.evaluate_f32_parameter(&source_frame, context.time, 0.0);
            let mut samples = Vec::with_capacity(exposure.samples as usize);
            let shift = |time: TimelineTime| {
                time.checked_sub(context.time).map_err(|error| invalid(effect, error))
            };
            for i in 0..exposure.samples {
                let offset = exposure.offset(i);
                let position = if use_speed {
                    source_position_from_speed(
                        effect,
                        frame,
                        context.time,
                        curve.as_ref(),
                        constant,
                        offset,
                    )?
                } else if let Some(query) = &curve {
                    let at = AutomationQueryTime::new(
                        context.time.to_f64() + offset / frame.frame_rate().to_f64(),
                    )
                    .map_err(|error| invalid(effect, error))?;
                    f64::from(
                        query
                            .evaluate(at)
                            .map_err(|error| invalid(effect, error))?
                            .as_f32()
                            .ok_or_else(|| {
                                invalid(effect, "Timewarp source frame is not numeric")
                            })?,
                    )
                } else {
                    f64::from(source)
                };
                let (first, next, weight) = source_samples(effect, frame, position, method)?;
                samples.push((shift(first)?, next.map(shift).transpose()?, weight));
                if !use_speed && curve.is_none() {
                    break;
                }
            }
            append_samples(effect, context, graph, &samples, method)
        }))
        .with_retained_resource_bytes(retained_bytes),
    )
}

fn source_position_from_speed(
    effect: &EffectNode,
    frame: crate::EffectFrameContext,
    time: TimelineTime,
    curve: Option<&PreparedPropertyQuery>,
    speed: f32,
    offset: f64,
) -> Result<f64, EffectGraphBuildError> {
    let range = frame.available_range();
    let fps = frame.frame_rate();
    let elapsed = time.distance_from_f64(range.start);
    let half_frame = (0.5 + offset) / fps.to_f64();
    let (initial_speed, integral) = if let Some(curve) = curve {
        let at = |time| AutomationQueryTime::new(time).map_err(|error| invalid(effect, error));
        let start = at(range.start.to_f64())?;
        let center = at(time.to_f64() + half_frame)?;
        let initial_speed = curve
            .evaluate(start)
            .map_err(|error| invalid(effect, error))?
            .as_f32()
            .ok_or_else(|| invalid(effect, "Timewarp speed is not numeric"))?;
        let integral = curve.integrals(start, center).map_err(|error| invalid(effect, error))?;
        let [integral] = integral.as_slice() else {
            return Err(invalid(effect, "Timewarp speed must have one channel"));
        };
        (initial_speed, *integral)
    } else {
        (speed, (elapsed + half_frame) * f64::from(speed))
    };
    // Picture centers sit half a frame from the interval boundary. Reverse
    // motion starts at the right edge of the last available picture.
    let origin = if initial_speed < 0.0 {
        last_frame(range.duration, fps).map_err(|error| invalid(effect, error))? as f64 + 1.0
    } else {
        0.0
    };
    Ok(origin + integral * (fps.to_f64() / 100.0) - 0.5)
}

fn last_frame(
    duration: TimelineTime,
    fps: Rational,
) -> Result<i64, mondrian_core::TimelineTimeError> {
    Ok(duration.to_frame_position(fps, FrameRounding::Ceil)?.frame.saturating_sub(1))
}

// Weight the motion guide only. Reconstruction samples the original
// working-space pixels. Normalization keeps confidence independent of gain.
fn guide_weights(effect: &EffectNode, context: EffectEvalContext) -> [f32; 3] {
    let weights = WEIGHTS.map(|(key, _, default)| {
        let id = builtin_parameter_id(&EffectType::Timewarp, key);
        effect.evaluate_f32_parameter(&id, context.time, default)
    });
    let sum = weights.iter().sum::<f32>();
    if sum > 0. {
        weights.map(|v| v / sum)
    } else {
        context.working_color_space.luminance_coefficients()
    }
}

fn source_samples(
    effect: &EffectNode,
    frame: crate::EffectFrameContext,
    position: f64,
    method: Method,
) -> Result<(TimelineTime, Option<TimelineTime>, f32), EffectGraphBuildError> {
    if !position.is_finite() {
        return Err(invalid(effect, "Timewarp source position must be finite"));
    }
    let range = frame.available_range();
    let fps = frame.frame_rate();
    let last = last_frame(range.duration, fps).map_err(|error| invalid(effect, error))?;
    let rounded = position.round();
    let tolerance = (16.0 * f64::EPSILON * position.abs().max(1.0)).min(1.0e-6);
    let position = if (position - rounded).abs() <= tolerance {
        rounded
    } else {
        position
    };
    let position = position.clamp(0.0, last as f64);
    let frame_index = (position.floor() as i64).min(last);
    let weight = (position - frame_index as f64) as f32;
    let instant = |index| {
        TimelineTime::from_frame_position(FramePosition::new(
            index,
            Rational::new(fps.den, fps.num),
        ))
        .and_then(|time| range.start.checked_add(time))
        .map_err(|error| invalid(effect, error))
    };
    // Use the outgoing pair at an exact source tick and the last valid
    // incoming pair at the end. A one-frame range has no correspondence.
    if method.diagnostic() && last > 0 {
        let start = frame_index.min(last - 1);
        return Ok((instant(start)?, Some(instant(start + 1)?), 0.0));
    }
    let (first, following, weight) =
        if !matches!(method, Method::Hold) && frame_index < last && weight > 0.0 {
            if weight == 1.0 {
                (instant(frame_index + 1)?, None, 0.0)
            } else {
                (
                    instant(frame_index)?,
                    Some(instant(frame_index + 1)?),
                    weight,
                )
            }
        } else {
            (instant(frame_index)?, None, 0.0)
        };
    Ok((first, following, weight))
}

fn append_samples(
    effect: &EffectNode,
    context: EffectEvalContext,
    graph: &mut EffectGraphBuilderState,
    samples: &[(TimelineTime, Option<TimelineTime>, f32)],
    method: Method,
) -> Result<(), EffectGraphBuildError> {
    let (first, following, weight) = samples[0];
    let repeated = samples.iter().all(|v| *v == samples[0]);
    if repeated
        && !guided(effect, method)
        && !method.diagnostic()
        && (following.is_none() || !matches!(method, Method::Motion(..)))
    {
        if !first.is_zero() || following.is_some() {
            graph.append_unary(EffectRenderOp::TemporalFrameResample { first, following, weight });
        }
        return Ok(());
    }
    let (algorithm, detail, smoothing) = if let Method::Motion(algorithm, _) = method {
        let detail = integer(effect, context.time, "vector_detail", 20)?;
        if !(5..=100).contains(&detail) {
            return Err(invalid(effect, "invalid motion vector detail"));
        }
        let smooth = |key| {
            effect.evaluate_f32_parameter(
                &builtin_parameter_id(&EffectType::Timewarp, key),
                context.time,
                500.,
            )
        };
        let smoothing = crate::dense_flow::FlowSmoothing::new(
            smooth("global_smoothing"),
            smooth("local_smoothing"),
            integer(effect, context.time, "smoothing_iterations", 5)?,
        )
        .ok_or_else(|| invalid(effect, "invalid vector smoothing controls"))?;
        (Some(algorithm), detail as u8, smoothing)
    } else {
        (None, 20, Default::default())
    };
    let grade = crate::motion_window::InterpolationGrade::from_samples(
        if repeated { &samples[..1] } else { samples },
        algorithm,
        detail,
        context.working_color_space,
        guide_weights(effect, context),
        smoothing,
    );
    let grade = if let Method::Motion(_, view) = method {
        grade.with_warp(warp_policy(view, effect, context.time)?)
    } else {
        grade
    };
    if guided(effect, method) {
        use crate::motion_window::{MaskChannel, MotionLayers};
        let mut grade = grade;
        let ids = ["warp_source", "mask_source"]
            .map(|key| builtin_parameter_id(&EffectType::Timewarp, key));
        let [warp, mask] = ids.each_ref().map(|id| {
            effect
                .evaluate_visual_source_parameter(id)
                .is_some_and(|r| r != mondrian_core::VisualSourceReference::Unbound)
        });
        grade.layers = MotionLayers {
            warp,
            mask: if mask {
                Some(
                    match effect
                        .evaluate_enum_parameter(
                            &builtin_parameter_id(&EffectType::Timewarp, "mask_channel"),
                            context.time,
                        )
                        .as_deref()
                    {
                        Some("alpha") => MaskChannel::Alpha,
                        Some("red") => MaskChannel::Red,
                        Some("green") => MaskChannel::Green,
                        Some("blue") => MaskChannel::Blue,
                        Some("luma") => MaskChannel::Luma,
                        _ => return Err(invalid(effect, "unknown motion mask channel")),
                    },
                )
            } else {
                None
            },
        };
        let op = crate::MultiSourceEffect::GuidedMotion(Arc::new(grade));
        let ports = super::visual_source_ports(graph, effect, &op, ids.each_ref())?;
        graph.append_multi_source(op, ports);
    } else {
        graph.append_unary(EffectRenderOp::MotionInterpolate { grade: Arc::new(grade) });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        instantiate_effect_node, prepare_temporal_frame_execution, EffectExecutionContinuity,
        EffectFrameContext, EffectFrameExtent, EffectProjectGeometry,
        EffectTemporalExecutionRequest, LutPreparationCache, PreparedEffectProgram,
        TemporalGpuStepOperation,
    };
    use mondrian_core::{
        ExecutionCancellationToken, ImageSampling, Keyframe, SampleAspectRatio, TimelineTimeRange,
        WorkingColorSpace,
    };

    fn authored(values: &[(&str, PropertyValue)]) -> EffectNode {
        let mut effect = instantiate_effect_node(EffectType::Timewarp).unwrap();
        for (key, value) in values {
            effect
                .set_static_value_by_parameter(
                    &EffectType::Timewarp.parameter_id(key).unwrap(),
                    value.clone(),
                )
                .unwrap();
        }
        effect
    }

    fn program(
        effects: &[EffectNode],
        fps: Rational,
        start: TimelineTime,
    ) -> PreparedEffectProgram {
        let context = EffectFrameContext::new(
            fps,
            EffectProjectGeometry::new(6, 4, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(start, TimelineTime::new(2, 1).unwrap()).unwrap(),
        )
        .unwrap();
        PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            effects,
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
    }

    fn frozen(
        program: &PreparedEffectProgram,
        now: TimelineTime,
    ) -> crate::PreparedEffectTemporalExecution {
        let extent = EffectFrameExtent::new(6, 4);
        let request = EffectTemporalExecutionRequest::new(
            1,
            EffectExecutionContinuity::Discontinuous,
            now,
            extent,
            ImageSampling::UNIT_SQUARE,
            extent.full_frame_roi(),
            ExecutionCancellationToken::new(),
        );
        prepare_temporal_frame_execution(program, &request, |_| Ok(1)).unwrap()
    }

    #[test]
    fn timewarp_trailing_single_tap_uses_the_same_midpoint_in_audit_and_execution() {
        let effect = authored(&[
            ("speed", PropertyValue::Float(100.)),
            ("motion_blur", PropertyValue::Bool(true)),
            ("shutter_control", PropertyValue::Int(2)),
            ("shutter_angle", PropertyValue::Float(720.)),
            ("shutter_samples", PropertyValue::Int(1)),
        ]);
        let program = program(
            std::slice::from_ref(&effect),
            Rational::FPS_25,
            TimelineTime::ZERO,
        );
        let expected = TimelineTime::new(24, 25).unwrap();
        assert_eq!(
            source_window(
                &effect,
                program.frame_context().unwrap(),
                Some((TimelineTime::ONE, TimelineTime::ONE))
            )
            .unwrap(),
            Some((expected, expected))
        );
        let execution = frozen(&program, TimelineTime::ONE);
        assert_eq!(
            execution
                .demands()
                .requests()
                .iter()
                .map(|request| request.time())
                .collect::<Vec<_>>(),
            [expected]
        );
    }

    #[test]
    fn timewarp_shutter_maps_each_output_tap_before_requesting_real_source_pairs() {
        let at = |i| TimelineTime::new(i, 25).unwrap();
        for (speed, first) in [(100., 19), (-100., 27)] {
            let effect = authored(&[
                ("method", PropertyValue::Enum("pixel_motion".into())),
                ("speed", PropertyValue::Float(speed)),
                ("motion_blur", PropertyValue::Bool(true)),
                ("shutter_control", PropertyValue::Int(1)),
                ("shutter_angle", PropertyValue::Float(720.)),
                ("shutter_phase", PropertyValue::Float(180.)),
                ("shutter_samples", PropertyValue::Int(4)),
                ("smoothing_iterations", PropertyValue::Int(8)),
            ]);
            let program = program(std::slice::from_ref(&effect), Rational::FPS_25, at(0));
            let frame = program.frame_context().unwrap();
            assert_eq!(
                source_window(&effect, frame, Some((at(20), at(20)))).unwrap(),
                Some((at(first), at(first + 3)))
            );
            let execution = frozen(&program, at(20));
            let mut times: Vec<_> =
                execution.demands().requests().iter().map(|r| r.time()).collect();
            times.sort();
            assert_eq!(
                times,
                [at(first), at(first + 1), at(first + 2), at(first + 3)]
            );
            let gpu = execution.plan_gpu_execution().unwrap();
            let TemporalGpuStepOperation::Motion { inputs, grade } = gpu.steps()[0].operation()
            else {
                panic!("one integrated exposure expected")
            };
            assert_eq!(inputs.len(), 4);
            let filter = grade.filter();
            assert_eq!(
                filter.flow_plan([6, 4]).unwrap().smoothing().iterations(),
                8
            );
            let pairs: Vec<_> = filter.pairs().map(|p| (p.from, p.to, p.phases.len())).collect();
            assert_eq!(pairs, [(0, 1, 1), (1, 2, 2), (2, 3, 1)]);
        }
    }

    #[test]
    fn timewarp_animated_source_shutter_integrates_coverage_and_coalesces_owner_edges() {
        let at = |i| TimelineTime::new(i, 25).unwrap();
        let mut effect = authored(&[
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("motion_blur", PropertyValue::Bool(true)),
            ("shutter_control", PropertyValue::Int(1)),
            ("shutter_angle", PropertyValue::Float(900.)),
            ("shutter_samples", PropertyValue::Int(5)),
        ]);
        for (time, value) in [(at(0), 0.), (at(10), 10.)] {
            effect
                .properties
                .set_keyframe(
                    &EffectType::Timewarp.property_path("source_frame"),
                    Keyframe::linear(time, PropertyValue::Float(value)),
                )
                .unwrap();
        }
        let execution = frozen(&program(&[effect], Rational::FPS_25, at(0)), at(0));
        let gpu = execution.plan_gpu_execution().unwrap();
        let TemporalGpuStepOperation::Motion { inputs, grade } = gpu.steps()[0].operation() else {
            panic!("motion exposure expected")
        };
        assert_eq!(inputs.len(), 2);
        let filter = grade.filter();
        assert!(!filter.uses_flow());
        assert_eq!(filter.scratch_bytes([1, 1]).unwrap(), 16);
        assert_eq!(filter.scratch_bytes([16_385, 1]).unwrap(), 16_385 * 16);
        assert!(filter.scratch_bytes([0, 1]).is_err());
        assert!(filter.scratch_bytes([u32::MAX, u32::MAX]).is_err());
        let frames: [&[[f32; 4]]; 2] = [&[[55., 0., 0., 0.]], &[[0., 2., 0., 1.]]];
        let result = filter.frame([1, 1], &frames, 16, || Ok::<_, ()>(())).unwrap();
        // Three clamped samples, one half-frame, one fully visible.
        assert_eq!(result[0], [0., 2., 0., 0.3]);
        assert!(filter.frame([1, 1], &frames, 15, || Ok::<_, ()>(())).is_err());
    }

    #[test]
    fn timewarp_shutter_speed_ramp_integrates_at_each_subframe() {
        let mut effect = authored(&[
            ("motion_blur", PropertyValue::Bool(true)),
            ("shutter_control", PropertyValue::Int(1)),
            ("shutter_angle", PropertyValue::Float(720.)),
            ("shutter_samples", PropertyValue::Int(2)),
        ]);
        for (time, speed) in [
            (TimelineTime::ZERO, 0.),
            (TimelineTime::new(2, 1).unwrap(), 100.),
        ] {
            effect
                .properties
                .set_keyframe(
                    &EffectType::Timewarp.property_path("speed"),
                    Keyframe::linear(time, PropertyValue::Float(speed)),
                )
                .unwrap();
        }
        let execution = frozen(
            &program(&[effect], Rational::new(4, 1), TimelineTime::ZERO),
            TimelineTime::ONE,
        );
        let gpu = execution.plan_gpu_execution().unwrap();
        let TemporalGpuStepOperation::Motion { grade, .. } = gpu.steps()[0].operation() else {
            panic!("ramp samples must not be replaced by a center estimate")
        };
        let phases: Vec<_> =
            grade.filter().pairs().flat_map(|s| s.phases.iter().copied()).collect();
        // Integrated speed gives t² - 1/2 at t = 1 and 5/4 seconds.
        assert_eq!(phases, [0.5, 0.0625]);
    }

    #[test]
    fn timewarp_mixes_two_samples_of_the_entering_stage_on_an_exact_fractional_grid() {
        let fps = Rational::new(30_000, 1001);
        let start = TimelineTime::new(1, 120).unwrap();
        let at = |frame: i64| {
            start.checked_add(TimelineTime::new(frame * 1001, 30_000).unwrap()).unwrap()
        };
        let prefix = instantiate_effect_node(EffectType::Invert).unwrap();
        let effect = authored(&[
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("method", PropertyValue::Enum("frame_mix".into())),
            ("source_frame", PropertyValue::Float(1.25)),
        ]);
        let execution = frozen(&program(&[prefix, effect], fps, start), at(8));
        let mut times = execution
            .demands()
            .requests()
            .iter()
            .map(|request| request.time())
            .collect::<Vec<_>>();
        times.sort();
        assert_eq!(times, [at(1), at(2)]);
        let gpu = execution.plan_gpu_execution().unwrap();
        assert_eq!(gpu.contexts().len(), 3);
        assert_eq!(
            gpu.step_count(),
            3,
            "each sample evaluates its own upstream prefix"
        );
        assert!(matches!(
            gpu.steps().last().unwrap().operation(),
            TemporalGpuStepOperation::TemporalBlend { input, sample, mix }
                if input != sample && *mix == 0.25
        ));
    }

    #[test]
    fn timewarp_pins_the_mask_and_picture_to_each_real_guide_instant() {
        use mondrian_core::{SequenceId, VisualSourceReference};
        let layer = || {
            PropertyValue::VisualSource(VisualSourceReference::Sequence {
                sequence_id: SequenceId::new(),
                retime: Default::default(),
            })
        };
        let at = |i| TimelineTime::new(i, 25).unwrap();
        for (speed, now, taps) in [
            (50., at(9), vec![4, 5]),
            (100., at(9), vec![9]),
            // At unity speed a guided subframe still reads the bracketing pair.
            (100., TimelineTime::new(17, 50).unwrap(), vec![8, 9]),
            (0., at(9), vec![0]),
        ] {
            let node = authored(&[
                ("method", PropertyValue::Enum("pixel_motion".into())),
                ("speed", PropertyValue::Float(speed)),
                ("warp_source", layer()),
                ("mask_source", layer()),
            ]);
            let p = program(&[node], Rational::FPS_25, TimelineTime::ZERO);
            let mut ranges = vec![];
            p.visit_visual_source_windows_in_range(Some((now, now)), |_, _, _, _, range| {
                ranges.push(range)
            })
            .unwrap();
            assert_eq!(
                ranges,
                vec![Some((at(taps[0]), at(*taps.last().unwrap()))); 2]
            );
            let e = frozen(&p, now);
            let mut aux = e
                .auxiliary_demands()
                .demands()
                .iter()
                .map(|d| (d.context_time(), d.slot()))
                .collect::<Vec<_>>();
            aux.sort();
            assert_eq!(
                aux,
                taps.iter().flat_map(|&n| [(at(n), 0), (at(n), 1)]).collect::<Vec<_>>()
            );
            let gpu = e.plan_gpu_execution().unwrap();
            let TemporalGpuStepOperation::Motion { inputs, grade } = gpu.steps()[0].operation()
            else {
                panic!("missing guided timewarp")
            };
            assert_eq!(inputs.len(), taps.len() * 3);
            assert_eq!(grade.filter().picture_index(0), taps.len());
            assert_eq!(grade.filter().mask_index(0), Some(2 * taps.len()));
        }
    }

    #[test]
    fn timewarp_flow_views_request_one_real_pair_at_exact_speed_even_with_a_shutter() {
        for (index, view) in ["forward", "backward", "confidence"].into_iter().enumerate() {
            let node = authored(&[
                ("method", PropertyValue::Enum("pixel_motion".into())),
                ("flow_view", PropertyValue::Enum(view.into())),
                ("speed", PropertyValue::Float(100.)),
                ("motion_blur", PropertyValue::Bool(true)),
                ("shutter_samples", PropertyValue::Int(21)),
            ]);
            let execution = frozen(
                &program(&[node], Rational::FPS_25, TimelineTime::ZERO),
                TimelineTime::new(8, 25).unwrap(),
            );
            let gpu = execution.plan_gpu_execution().unwrap();
            let TemporalGpuStepOperation::Motion { grade, inputs, .. } =
                gpu.steps().last().unwrap().operation()
            else {
                panic!("diagnostic skipped");
            };
            assert_eq!(inputs.len(), 2);
            let filter = grade.filter();
            assert_eq!(
                filter.projection_controls([60, 40])[1][3],
                (index + 1) as u32
            );
            assert_eq!(
                filter.window().shifts(),
                [TimelineTime::ZERO, TimelineTime::new(1, 25).unwrap()]
            );
        }
    }

    #[test]
    fn timewarp_projection_rounds_percent_edges_at_actual_pixel_centers() {
        let node = authored(&[
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("method", PropertyValue::Enum("pixel_motion".into())),
            ("source_frame", PropertyValue::Float(3.5)),
            ("error_threshold", PropertyValue::Float(1.5)),
            ("one_sided", PropertyValue::Bool(true)),
            ("warp_filter", PropertyValue::Enum("nearest".into())),
            ("block_size", PropertyValue::Int(21)),
            ("adapt_brightness", PropertyValue::Bool(true)),
            ("warp_left", PropertyValue::Float(25.)),
            ("warp_right", PropertyValue::Float(75.)),
            ("warp_bottom", PropertyValue::Float(20.)),
            ("warp_top", PropertyValue::Float(60.)),
        ]);
        let execution = frozen(
            &program(&[node], Rational::FPS_25, TimelineTime::ZERO),
            TimelineTime::new(8, 25).unwrap(),
        );
        let gpu = execution.plan_gpu_execution().unwrap();
        let TemporalGpuStepOperation::Motion { grade, .. } =
            gpu.steps().last().unwrap().operation()
        else {
            panic!("missing projection")
        };
        let filter = grade.filter();
        assert_eq!(
            filter.flow_plan([6, 4]).unwrap().levels().next().unwrap().support,
            crate::dense_flow::MatchSupport::new(21, true).unwrap()
        );
        assert_eq!(
            filter.projection_controls([6, 4]),
            [[1, 2, 4, 3], [2.25_f32.to_bits(), 1, 1, 0]]
        );
        assert_eq!(filter.projection_controls([20, 10])[0], [5, 4, 15, 8]);
    }

    #[test]
    fn timewarp_motion_samples_the_prefix_only_at_the_two_source_instants() {
        let at = |i| TimelineTime::new(i, 25).unwrap();
        for (position, first) in [(1.25, 1), (12.25, 12), (8.25, 8)] {
            let prefix = instantiate_effect_node(EffectType::Invert).unwrap();
            let effect = authored(&[
                ("adjust_by", PropertyValue::Enum("source_frame".into())),
                ("method", PropertyValue::Enum("pixel_motion".into())),
                ("source_frame", PropertyValue::Float(position)),
                (
                    "flow_algorithm",
                    PropertyValue::Enum("translation_lk".into()),
                ),
                ("vector_detail", PropertyValue::Int(68)),
                ("red_weight", PropertyValue::Float(0.)),
                ("blue_weight", PropertyValue::Float(0.)),
            ]);
            let execution = frozen(&program(&[prefix, effect], Rational::FPS_25, at(0)), at(8));
            let mut times =
                execution.demands().requests().iter().map(|r| r.time()).collect::<Vec<_>>();
            times.sort();
            assert_eq!(times, [at(first), at(first + 1)]);
            let gpu = execution.plan_gpu_execution().unwrap();
            assert_eq!(gpu.step_count(), 3);
            let TemporalGpuStepOperation::Motion { inputs, grade } =
                gpu.steps().last().unwrap().operation()
            else {
                panic!()
            };
            assert_eq!(inputs.len(), 2);
            assert_ne!(inputs[0], inputs[1]);
            assert_eq!(grade.filter().detail(), 68);
            assert_eq!(grade.filter().luma(), [0., 1., 0.]);
            assert_eq!(
                grade.filter().mask_luma(),
                WorkingColorSpace::LinearRec709.luminance_coefficients()
            );
            assert!(grade.filter().accepts_working_space(WorkingColorSpace::LinearRec709));
            assert!(!grade.filter().accepts_working_space(WorkingColorSpace::LinearRec2020));
            assert_eq!(grade.filter().pairs().next().unwrap().phases, &[0.25]);
        }
    }

    #[test]
    fn timewarp_auxiliary_audit_matches_the_two_real_source_and_map_demands() {
        use mondrian_core::{SequenceId, VisualSourceReference};
        let at = |i| TimelineTime::new(i, 25).unwrap();
        let start = at(7);
        let reference = VisualSourceReference::Sequence {
            sequence_id: SequenceId::new(),
            retime: Default::default(),
        };
        let mut prefix = instantiate_effect_node(EffectType::SetMatte).unwrap();
        prefix
            .set_static_value_by_parameter(
                &EffectType::SetMatte.parameter_id("matte_source").unwrap(),
                PropertyValue::VisualSource(reference),
            )
            .unwrap();
        for (method, value, indices) in [
            ("pixel_motion", 3.5, vec![10, 11]),
            ("frame_mix", 35.5, vec![42, 43]),
            ("whole_frames", 1.5, vec![8]),
            ("pixel_motion", 5000., vec![56]),
        ] {
            let retime = authored(&[
                ("method", PropertyValue::Enum(method.into())),
                ("adjust_by", PropertyValue::Enum("source_frame".into())),
                ("source_frame", PropertyValue::Float(value)),
            ]);
            let program = program(&[prefix.clone(), retime], Rational::FPS_25, start);
            let now = at(27);
            let mut ranges = vec![];
            program
                .visit_visual_source_windows_in_range(
                    Some((now, now)),
                    |source, _, _, _, bounds| {
                        assert_eq!(source, reference);
                        ranges.push(bounds.unwrap());
                    },
                )
                .unwrap();
            let expected = indices.into_iter().map(at).collect::<Vec<_>>();
            assert_eq!(ranges, [(expected[0], *expected.last().unwrap())]);
            let execution = frozen(&program, now);
            let mut primary = execution
                .demands()
                .requests()
                .iter()
                .map(|request| request.time())
                .collect::<Vec<_>>();
            let mut auxiliary = execution
                .auxiliary_demands()
                .demands()
                .iter()
                .map(|request| request.context_time())
                .collect::<Vec<_>>();
            primary.sort();
            auxiliary.sort();
            assert_eq!(primary, expected);
            assert_eq!(auxiliary, expected);
        }
    }

    #[test]
    fn timewarp_dependency_projection_handles_reverse_and_non_monotone_curves() {
        let at = |i| TimelineTime::new(i, 25).unwrap();
        let start = at(7);
        let selected = Some((at(15), at(19)));
        let context = program(&[], Rational::FPS_25, start).frame_context().unwrap();
        for (speed, expected) in [
            (100., None),
            (-100., Some((at(44), at(48)))),
            (0., Some((start, start))),
        ] {
            let effect = authored(&[("speed", PropertyValue::Float(speed))]);
            assert_eq!(source_window(&effect, context, selected).unwrap(), expected);
        }
        let mut effect = authored(&[]);
        for (time, speed) in [(at(15), 100.), (at(17), -50.), (at(19), 100.)] {
            effect
                .properties
                .set_keyframe(
                    &EffectType::Timewarp.property_path("speed"),
                    Keyframe::linear(time, PropertyValue::Float(speed)),
                )
                .unwrap();
        }
        assert_eq!(
            source_window(&effect, context, selected).unwrap(),
            Some((start, at(56)))
        );
        let execution = frozen(&program(&[effect], Rational::FPS_25, start), at(18));
        assert!(execution.demands().requests().len() <= 2);
    }

    #[test]
    fn timewarp_exact_positions_need_no_flow_and_default_is_frame_mix() {
        let default = authored(&[]);
        let exec = frozen(
            &program(&[default], Rational::FPS_25, TimelineTime::ZERO),
            TimelineTime::new(3, 25).unwrap(),
        );
        assert!(matches!(
            exec.plan_gpu_execution().unwrap().steps()[0].operation(),
            TemporalGpuStepOperation::TemporalBlend { .. }
        ));
        let effect = authored(&[
            ("method", PropertyValue::Enum("pixel_motion".into())),
            ("adjust_by", PropertyValue::Enum("source_frame".into())),
            ("source_frame", PropertyValue::Float(5.)),
        ]);
        let exec = frozen(
            &program(&[effect], Rational::FPS_25, TimelineTime::ZERO),
            TimelineTime::ONE,
        );
        assert_eq!(exec.demands().requests().len(), 1);
        assert!(matches!(
            exec.plan_gpu_execution().unwrap().steps()[0].operation(),
            TemporalGpuStepOperation::TemporalHold { .. }
        ));
    }

    #[test]
    fn timewarp_speed_curve_uses_accumulated_distance_at_the_output_center() {
        let mut effect = authored(&[("method", PropertyValue::Enum("frame_mix".into()))]);
        for (time, speed) in [
            (TimelineTime::ZERO, 0.0),
            (TimelineTime::new(2, 1).unwrap(), 100.0),
        ] {
            effect
                .properties
                .set_keyframe(
                    &EffectType::Timewarp.property_path("speed"),
                    Keyframe::linear(time, PropertyValue::Float(speed)),
                )
                .unwrap();
        }
        let execution = frozen(
            &program(&[effect], Rational::new(4, 1), TimelineTime::ZERO),
            TimelineTime::ONE,
        );
        let mut times = execution
            .demands()
            .requests()
            .iter()
            .map(|request| request.time())
            .collect::<Vec<_>>();
        times.sort();
        assert_eq!(
            times,
            [TimelineTime::ZERO, TimelineTime::new(1, 4).unwrap()]
        );
        let gpu = execution.plan_gpu_execution().unwrap();
        assert!(matches!(
            gpu.steps().last().unwrap().operation(),
            TemporalGpuStepOperation::TemporalBlend { mix, .. } if *mix == 0.765625
        ));
    }

    #[test]
    fn timewarp_hold_and_reverse_request_only_the_selected_frame() {
        for (speed, time, expected) in [
            (-100.0, TimelineTime::ZERO, TimelineTime::new(7, 4).unwrap()),
            (0.0, TimelineTime::ONE, TimelineTime::ZERO),
            (1000.0, TimelineTime::ONE, TimelineTime::new(7, 4).unwrap()),
        ] {
            let effect = authored(&[("speed", PropertyValue::Float(speed))]);
            let program = program(&[effect], Rational::new(4, 1), TimelineTime::ZERO);
            let execution = frozen(&program, time);
            let [sample] = execution.demands().requests() else {
                panic!("whole frames require one exact sample");
            };
            assert_eq!(sample.time(), expected);
            let gpu = execution.plan_gpu_execution().unwrap();
            assert!(matches!(
                gpu.steps().first().unwrap().operation(),
                TemporalGpuStepOperation::TemporalHold { .. }
            ));
        }
        let effect = authored(&[("speed", PropertyValue::Float(100.0))]);
        let program = program(&[effect], Rational::new(4, 1), TimelineTime::ZERO);
        assert!(program
            .evaluate(TimelineTime::new(1, 8).unwrap())
            .unwrap()
            .graph()
            .is_identity());
    }
}
