//! Author time mapping for held, blended and motion-compensated retiming.

use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property, EffectEvalContext,
    EffectGraphBuildError, PreparedEffectEvaluator,
};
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
    for (key, label, default, options) in [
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
    Motion(crate::dense_flow::FlowAlgorithm),
}

pub(crate) fn uses_motion(effect: &EffectNode) -> bool {
    let id = builtin_parameter_id(&EffectType::Timewarp, "method");
    effect.evaluate_enum_parameter(&id, TimelineTime::ZERO).as_deref() == Some("pixel_motion")
}

fn selection(effect: &EffectNode) -> Result<(Method, bool), EffectGraphBuildError> {
    let option = |key| {
        let id = builtin_parameter_id(&EffectType::Timewarp, key);
        effect.evaluate_enum_parameter(&id, TimelineTime::ZERO)
    };
    let method = match option("method").as_deref() {
        Some("whole_frames") => Method::Hold,
        Some("frame_mix") | None => Method::Mix,
        Some("pixel_motion") => Method::Motion(super::flow::algorithm(effect)?),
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
    let animated = crate::auto_correct::parameter_is_animated(effect, &id);
    let value = effect.evaluate_f32_parameter(
        &id,
        TimelineTime::ZERO,
        if use_speed { DEFAULT_SPEED } else { 0. },
    );
    if use_speed && !animated && value == 100. {
        return Ok(None);
    }
    let grid = frame.available_range();
    let (first, last) = selected.unwrap_or((grid.start, grid.start));
    let project = |time| {
        let position = if use_speed {
            source_position_from_speed(effect, frame, time, None, value)?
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
    let a = project(first)?;
    let b = if use_speed && last != first {
        project(last)?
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
    let curve = effect
        .properties
        .iter()
        .find_map(|(_, property)| {
            (use_speed
                && property.descriptor.parameter_id() == &speed
                && property.is_enabled()
                && property.is_animated())
            .then_some(property)
        })
        .map(|property| PreparedPropertyQuery::prepare(property, TimeScale::ONE))
        .transpose()
        .map_err(|error| invalid(effect, error))?;
    let retained_bytes = curve.as_ref().map_or(0, PreparedPropertyQuery::retained_bytes_estimate);
    let source_frame = builtin_parameter_id(&EffectType::Timewarp, "source_frame");
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let source_position = if use_speed {
                let constant = effect.evaluate_f32_parameter(&speed, context.time, DEFAULT_SPEED);
                if curve.is_none() && constant == 100.0 {
                    return Ok(());
                }
                let frame = context
                    .frame_context
                    .ok_or_else(|| invalid(effect, "Timewarp requires an owner frame grid"))?;
                source_position_from_speed(effect, frame, context.time, curve.as_ref(), constant)?
            } else {
                f64::from(effect.evaluate_f32_parameter(&source_frame, context.time, 0.0))
            };
            append_sample(effect, context, graph, source_position, method)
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
) -> Result<f64, EffectGraphBuildError> {
    let range = frame.available_range();
    let fps = frame.frame_rate();
    let elapsed = time.distance_from_f64(range.start);
    let half_frame = 0.5 / fps.to_f64();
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

fn append_sample(
    effect: &EffectNode,
    context: EffectEvalContext,
    graph: &mut EffectGraphBuilderState,
    position: f64,
    method: Method,
) -> Result<(), EffectGraphBuildError> {
    let frame = context
        .frame_context
        .ok_or_else(|| invalid(effect, "Timewarp requires an owner frame grid"))?;
    let (first, following, weight) = source_samples(effect, frame, position, method)?;
    let offset =
        |time: TimelineTime| time.checked_sub(context.time).map_err(|error| invalid(effect, error));
    let first = offset(first)?;
    let following = following.map(offset).transpose()?;
    if let (Method::Motion(algorithm), Some(next)) = (method, following) {
        let id = builtin_parameter_id(&EffectType::Timewarp, "vector_detail");
        let detail = match effect.evaluate_parameter(&id, context.time) {
            Some(PropertyValue::Int(n @ 5..=100)) => n as u8,
            None => 20,
            _ => return Err(invalid(effect, "invalid motion vector detail")),
        };
        let grade = crate::motion_window::InterpolationGrade::new(
            [first, next],
            weight,
            algorithm,
            detail,
            context.working_color_space,
            guide_weights(effect, context),
        );
        graph.append_unary(EffectRenderOp::MotionInterpolate { grade: Arc::new(grade) });
        return Ok(());
    }
    if !first.is_zero() || following.is_some() {
        graph.append_unary(EffectRenderOp::TemporalFrameResample { first, following, weight });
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
