//! Load frozen clip motion once. Replay needs neither a decoder nor a worker.
mod camera;
#[cfg(test)]
mod camera_tests;
#[cfg(test)]
mod planar_tests;
#[cfg(test)]
mod reframe_tests;
#[cfg(test)]
mod rolling_tests;
#[cfg(test)]
mod spherical_tests;
#[cfg(test)]
mod test_record;
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property, EffectEvalContext,
    EffectGraphBuildError, EffectResourceRecovery, PreparedEffectEvaluator,
};
use crate::{
    tracking::{
        baked_mesh::BakedMesh,
        motion::{effect_motion, MotionAnalysis, MotionPayload, MotionRecord},
        reframe::{ReframeAspect, ReframeLayout},
        rolling::{RollingMethod, RollingSettings, ScanDirection},
        spherical::{SphericalDirection, SphericalSettings},
    },
    EffectNode, EffectRenderOp, EffectType, MotionWarpGrade,
};
use mondrian_core::{
    automation::{ParameterEnumOption, PropertyBag, PropertyValue},
    ResolvedPictureGeometry, TimelineTime,
};
use std::sync::Arc;

pub(super) fn static_control(kind: &EffectType, key: &str) -> bool {
    match kind {
        EffectType::PlanarTracker => key != "smoothing",
        EffectType::CameraTracker => !matches!(key, "point_size" | "target_size"),
        EffectType::RollingShutterRepair => !matches!(key, "rate" | "detail"),
        EffectType::SphericalStabilizer => key != "smoothing",
        EffectType::AutoReframe => matches!(
            key,
            "reference_frame" | "sensitivity" | "aspect" | "custom_ratio" | "preference"
        ),
        _ => false,
    }
}

fn options(namespace: &str, entries: &[(&str, &str)]) -> Vec<ParameterEnumOption> {
    entries
        .iter()
        .map(|&(value, label)| {
            ParameterEnumOption::new(value, label, format!("mondrian.effect.{namespace}.{value}"))
        })
        .collect()
}

pub(super) fn define_properties(properties: &mut PropertyBag, kind: &EffectType) {
    match kind {
        EffectType::CameraTracker => camera::define_properties(properties, kind),
        EffectType::PlanarTracker => {
            let group = "平面跟踪";
            define_builtin_enum_property(
                properties,
                kind,
                "mode",
                group,
                "跟踪模式",
                "plane",
                options(
                    "planar_tracker.mode",
                    &[("point", "点"), ("plane", "平面"), ("mesh", "网格")],
                ),
            );
            define_builtin_property(
                properties,
                kind,
                "reference_frame",
                group,
                "参考帧",
                PropertyValue::Int(0),
                Some(0.00),
                Some(9999.0),
                Some(1.0),
            );
            define_builtin_property(
                properties,
                kind,
                "precision",
                group,
                "精度",
                PropertyValue::Float(50.0),
                Some(0.00),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "smoothing",
                group,
                "平滑",
                PropertyValue::Float(0.0),
                Some(0.00),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "expansion",
                group,
                "区域扩展",
                PropertyValue::Float(5.0),
                Some(-50.00),
                Some(50.0),
                Some(0.1),
            );
        }
        EffectType::SphericalStabilizer => {
            let group = "球面稳定";
            define_builtin_enum_property(
                properties,
                kind,
                "direction",
                group,
                "稳定方向",
                "all",
                options(
                    "spherical_stabilizer.direction",
                    &[
                        ("all", "全向"),
                        ("horizontal", "仅水平"),
                        ("vertical", "仅垂直"),
                    ],
                ),
            );
            define_builtin_property(
                properties,
                kind,
                "smoothing",
                group,
                "平滑度",
                PropertyValue::Float(50.),
                Some(0.),
                Some(100.),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "keep_level",
                group,
                "保持水平",
                PropertyValue::Bool(true),
                None,
                None,
                None,
            );
            define_builtin_enum_property(
                properties,
                kind,
                "crop",
                group,
                "裁切方式",
                "auto",
                options(
                    "spherical_stabilizer.crop",
                    &[("auto", "自动"), ("none", "不裁切"), ("fixed", "固定比例")],
                ),
            );
        }
        EffectType::RollingShutterRepair => {
            let group = "果冻效应修复";
            define_builtin_property(
                properties,
                kind,
                "rate",
                group,
                "果冻效应率",
                PropertyValue::Float(50.0),
                Some(0.00),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_enum_property(
                properties,
                kind,
                "direction",
                group,
                "扫描方向",
                "down",
                options(
                    "rolling_shutter_repair.direction",
                    &[
                        ("down", "从上到下"),
                        ("up", "从下到上"),
                        ("right", "从左到右"),
                        ("left", "从右到左"),
                    ],
                ),
            );
            define_builtin_enum_property(
                properties,
                kind,
                "method",
                group,
                "方法",
                "warp",
                options(
                    "rolling_shutter_repair.method",
                    &[("warp", "整体变形"), ("pixel_motion", "局部运动")],
                ),
            );
            define_builtin_property(
                properties,
                kind,
                "detailed",
                group,
                "详细分析",
                PropertyValue::Bool(false),
                None,
                None,
                None,
            );
            define_builtin_property(
                properties,
                kind,
                "detail",
                group,
                "像素运动细节",
                PropertyValue::Float(20.0),
                Some(5.00),
                Some(100.0),
                Some(0.1),
            );
        }
        EffectType::AutoReframe => {
            let group = "自动改幅";
            define_builtin_enum_property(
                properties,
                kind,
                "aspect",
                group,
                "目标比例",
                "sequence",
                options(
                    "auto_reframe.aspect",
                    &[
                        ("sequence", "继承序列"),
                        ("square", "1∶1"),
                        ("portrait_4_5", "4∶5"),
                        ("portrait_9_16", "9∶16"),
                        ("landscape_16_9", "16∶9"),
                        ("custom", "自定义"),
                    ],
                ),
            );
            define_builtin_property(
                properties,
                kind,
                "custom_ratio",
                group,
                "自定义宽高比",
                PropertyValue::Float(1.0),
                Some(0.01),
                Some(100.0),
                Some(0.01),
            );
            define_builtin_enum_property(
                properties,
                kind,
                "preference",
                group,
                "主体倾向",
                "subject",
                options(
                    "auto_reframe.preference",
                    &[("subject", "主体"), ("action", "动作")],
                ),
            );
            define_builtin_property(
                properties,
                kind,
                "sensitivity",
                group,
                "跟踪灵敏度",
                PropertyValue::Float(50.0),
                Some(0.00),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "smoothing",
                group,
                "关键帧平滑",
                PropertyValue::Float(50.0),
                Some(0.00),
                Some(100.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "max_zoom",
                group,
                "缩放上限",
                PropertyValue::Float(150.0),
                Some(100.00),
                Some(300.0),
                Some(0.1),
            );
            define_builtin_property(
                properties,
                kind,
                "reference_frame",
                group,
                "起始参考帧",
                PropertyValue::Int(0),
                Some(0.00),
                Some(9999.0),
                Some(1.0),
            );
        }

        _ => unreachable!("expected a registered clip motion effect"),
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
    if effect.effect_type == EffectType::CameraTracker {
        return camera::prepare(effect);
    }
    if effect.effect_type == EffectType::PlanarTracker {
        // A measurement on the source does not warp that source. Applying its
        // motion creates independent destination curves or a destination mesh.
        if let Some(mesh) = BakedMesh::from_effect(effect).map_err(|e| invalid(effect, e))? {
            let bytes = mesh.retained_bytes_estimate();
            return Ok(
                PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
                    let grade = mesh.grade_at(context.time).map_err(|e| invalid(effect, e))?;
                    if !grade.is_identity() {
                        graph.append_unary(EffectRenderOp::MotionWarp { grade: Arc::new(grade) });
                    }
                    Ok(())
                }))
                .with_retained_resource_bytes(bytes),
            );
        }
        effect_motion(effect).map_err(|e| invalid(effect, e))?;
        return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
    }
    let record = effect_motion(effect).map_err(|e| invalid(effect, e))?.ok_or_else(|| {
        EffectGraphBuildError::ResourceUnavailable {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            parameter_id: builtin_parameter_id(
                &effect.effect_type,
                match effect.effect_type {
                    EffectType::AutoReframe => "reference_frame",
                    EffectType::SphericalStabilizer => "direction",
                    _ => "detailed",
                },
            ),
            recovery: EffectResourceRecovery::AuthorEdit,
            reason: "this clip needs motion analysis".to_owned(),
        }
    })?;
    let bytes = record.retained_bytes_estimate();
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            if let Some(grade) = evaluate(effect, &context, &record)?
                && !grade.is_identity()
            {
                graph.append_unary(EffectRenderOp::MotionWarp {
                    grade: Arc::new(grade.with_source(record.source())),
                });
            }
            Ok(())
        }))
        .with_retained_resource_bytes(bytes),
    )
}

// A transition may legitimately extend beyond both measured endpoints. Hold
// the nearest observation there, while controls follow the full clip clock.
// Only standalone preparation uses a synthetic probe at zero.
pub(super) fn playback_times(
    context: &EffectEvalContext,
    first: TimelineTime,
    last: TimelineTime,
    end: TimelineTime,
) -> Option<(TimelineTime, TimelineTime)> {
    let requested = context.time;
    let time = match context.frame_context {
        Some(frame) if frame.available_range().contains(requested).ok()? => requested,
        Some(_) => return None,
        None if (first..end).contains(&requested) => requested,
        None if requested == TimelineTime::ZERO => first,
        None => return None,
    };
    Some((time, time.clamp(first, last)))
}

#[cfg(test)]
#[test]
fn clip_motion_transition_handles_hold_only_measurements() {
    use mondrian_core::{Rational, SampleAspectRatio, TimelineTimeRange, WorkingColorSpace};
    let t = |n| TimelineTime::new(n, 10).unwrap();
    let picture = super::EffectProjectGeometry::new(160, 96, SampleAspectRatio::SQUARE).unwrap();
    let frame = super::EffectFrameContext::new(
        Rational::new(10, 1),
        picture,
        TimelineTimeRange::new(t(-2), t(9)).unwrap(),
    )
    .unwrap();
    let read = |time| {
        playback_times(
            &EffectEvalContext {
                time,
                working_color_space: WorkingColorSpace::LinearRec709,
                frame_context: Some(frame),
            },
            t(0),
            t(3),
            t(4),
        )
    };
    assert_eq!(read(t(-2)), Some((t(-2), t(0))));
    assert_eq!(read(t(2)), Some((t(2), t(2))));
    assert_eq!(read(t(6)), Some((t(6), t(3))));
    assert_eq!(read(t(7)), None);
    assert_eq!(read(t(-3)), None);
}

fn evaluate(
    effect: &EffectNode,
    context: &EffectEvalContext,
    record: &MotionRecord,
) -> Result<Option<MotionWarpGrade>, EffectGraphBuildError> {
    let tracks = record.tracks();
    let first = tracks
        .time_at(0)
        .ok_or_else(|| invalid(effect, "missing first motion sample"))?;
    let last = tracks
        .time_at(tracks.frame_count() - 1)
        .ok_or_else(|| invalid(effect, "missing final motion sample"))?;
    let (time, sample_time) = playback_times(context, first, last, record.end())
        .ok_or_else(|| invalid(effect, "motion does not cover the clip time"))?;
    let select =
        |key| effect.evaluate_enum_parameter(&builtin_parameter_id(&effect.effect_type, key), time);
    let scalar = |key, default| {
        effect.evaluate_f32_parameter(
            &builtin_parameter_id(&effect.effect_type, key),
            time,
            default,
        )
    };
    match tracks {
        MotionAnalysis::Spherical(path) => {
            let direction = match select("direction").as_deref() {
                Some("all") => SphericalDirection::All,
                Some("horizontal") => SphericalDirection::Horizontal,
                Some("vertical") => SphericalDirection::Vertical,
                _ => return Err(invalid(effect, "invalid stabilization axis")),
            };
            let Some(PropertyValue::Bool(keep_level)) = effect.evaluate_parameter(
                &builtin_parameter_id(&effect.effect_type, "keep_level"),
                time,
            ) else {
                return Err(invalid(effect, "missing horizon constraint"));
            };
            let settings = SphericalSettings {
                direction,
                smoothing: scalar("smoothing", 50.),
                keep_level,
            };
            let rotation = path
                .correction_at(sample_time, settings)
                .map_err(|e| invalid(effect, e))?
                .unwrap_or([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]]);
            let crop = match select("crop").as_deref() {
                Some("auto") => crate::motion_warp::SphericalCrop::Automatic,
                Some("none") => crate::motion_warp::SphericalCrop::None,
                Some("fixed") => crate::motion_warp::SphericalCrop::Fixed,
                _ => return Err(invalid(effect, "invalid spherical crop")),
            };
            MotionWarpGrade::sphere(rotation, crop)
                .map(Some)
                .map_err(|e| invalid(effect, e))
        }
        MotionAnalysis::Rolling(rolling) => {
            let settings = RollingSettings {
                rate: scalar("rate", 50.),
                detail: scalar("detail", 20.),
                direction: match select("direction").as_deref() {
                    Some("down") => ScanDirection::TopToBottom,
                    Some("up") => ScanDirection::BottomToTop,
                    Some("right") => ScanDirection::LeftToRight,
                    Some("left") => ScanDirection::RightToLeft,
                    _ => return Err(invalid(effect, "invalid scan direction")),
                },
                method: match select("method").as_deref() {
                    Some("warp") => RollingMethod::Warp,
                    Some("pixel_motion") => RollingMethod::PixelMotion,
                    _ => return Err(invalid(effect, "invalid motion model")),
                },
            };
            rolling
                .mesh(sample_time, settings)
                .map_err(|e| invalid(effect, e))?
                .map(MotionWarpGrade::rolling)
                .transpose()
                .map_err(|e| invalid(effect, e))
        }
        MotionAnalysis::Reframe(path) => {
            let picture = record.picture();
            let aspect = match select("aspect").as_deref() {
                Some("sequence") => ReframeAspect::Sequence,
                Some("square") => ReframeAspect::Square,
                Some("portrait_4_5") => ReframeAspect::Portrait4x5,
                Some("portrait_9_16") => ReframeAspect::Portrait9x16,
                Some("landscape_16_9") => ReframeAspect::Landscape16x9,
                Some("custom") => ReframeAspect::Custom(f64::from(scalar("custom_ratio", 1.))),
                _ => return Err(invalid(effect, "invalid reframe aspect")),
            };
            let project = context
                .frame_context
                .map(|frame| {
                    let [w, h] = frame.project_geometry().canonical_size();
                    w / h
                })
                .unwrap_or_else(|| picture.display_aspect_ratio());
            let layout = ReframeLayout {
                aspect,
                smoothing: scalar("smoothing", 50.),
                max_zoom_percent: scalar("max_zoom", 150.),
            };
            let crop = path
                .crop_at(sample_time, picture, project, layout)
                .map_err(|e| invalid(effect, e))?;
            let ratio = aspect.resolve(project).map_err(|e| invalid(effect, e))?
                / picture.display_aspect_ratio();
            let source = encoded_rect(picture, crop.center, crop.extent);
            let dest = encoded_rect(picture, [0.5; 2], [ratio.min(1.), ratio.recip().min(1.)]);
            MotionWarpGrade::reframe(source, dest).map(Some).map_err(|e| invalid(effect, e))
        }
        MotionAnalysis::Camera(_) => Err(invalid(effect, "camera overlays do not warp the source")),
        MotionAnalysis::Planar(_) => Err(invalid(
            effect,
            "a planar measurement cannot reconstruct this effect",
        )),
    }
}

// Cardinal source orientations are signed axis permutations in normalized UV.
// Invert the permutation about the center, keeping non-square samples in the
// physical aspect calculation above. The output canvas stays the same size.
fn encoded_rect(picture: ResolvedPictureGeometry, center: [f64; 2], extent: [f64; 2]) -> [f64; 4] {
    let [a, b, _, c, d, _] = picture.source_to_display_affine().map(f64::from);
    let encoded = picture.encoded_resolution();
    let [w, h] = picture.display_extent();
    let axis = |u: f64, v: f64, size: u32| {
        let x = (u * f64::from(size) / w).round();
        let y = (v * f64::from(size) / h).round();
        let mid = 0.5 + x * (center[0] - 0.5) + y * (center[1] - 0.5);
        let radius = (x.abs() * extent[0] + y.abs() * extent[1]) * 0.5;
        [mid - radius, mid + radius]
    };
    let [left, right] = axis(a, c, encoded.width);
    let [top, bottom] = axis(b, d, encoded.height);
    [left, top, right, bottom]
}
