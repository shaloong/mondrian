//! Source analysis is independent of optional in-picture diagnostics.
//! Applying the camera to the sequence is a separate, explicit edit.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property, effect_motion,
    invalid, options, playback_times, EffectGraphBuildError, EffectNode, EffectRenderOp,
    EffectResourceRecovery, EffectType, MotionAnalysis, PreparedEffectEvaluator, PropertyBag,
    PropertyValue,
};
use crate::{tracking::camera::CameraRequest, PointTrailsGrade};
use std::sync::Arc;

pub(super) fn define_properties(p: &mut PropertyBag, kind: &EffectType) {
    let group = "3D 摄像机跟踪";
    define_builtin_enum_property(
        p,
        kind,
        "shot_type",
        group,
        "拍摄类型",
        "standard",
        options(
            "camera_tracker.shot_type",
            &[
                ("standard", "常规"),
                ("slow", "缓动"),
                ("fast", "快速"),
                ("handheld", "手持"),
            ],
        ),
    );
    define_builtin_property(
        p,
        kind,
        "horizontal_fov",
        group,
        "原片水平视角",
        PropertyValue::Float(0.),
        Some(0.),
        Some(180.),
        Some(0.1),
    );
    define_builtin_enum_property(
        p,
        kind,
        "show_points",
        group,
        "显示轨迹点",
        "projected",
        options(
            "camera_tracker.show_points",
            &[("measured", "实测位置"), ("projected", "重投影位置")],
        ),
    );
    define_builtin_property(
        p,
        kind,
        "render_points",
        group,
        "渲染跟踪点",
        PropertyValue::Bool(false),
        None,
        None,
        None,
    );
    for (key, label) in [("point_size", "跟踪点大小"), ("target_size", "目标大小")] {
        define_builtin_property(
            p,
            kind,
            key,
            group,
            label,
            PropertyValue::Float(100.),
            Some(0.),
            Some(10000.),
            Some(1.),
        );
    }
    define_builtin_enum_property(
        p,
        kind,
        "solve_method",
        group,
        "解决方法",
        "perspective",
        options(
            "camera_tracker.solve_method",
            &[
                ("perspective", "透视"),
                ("strict", "严格透视"),
                ("ground", "下部地面"),
                ("continuous", "连续点"),
                ("rotation", "固定中心旋转"),
            ],
        ),
    );
    for (key, label) in [
        ("detailed", "详细分析"),
        ("auto_delete", "跨时间自动删除点"),
        ("hide_warning", "隐藏警告横幅"),
    ] {
        define_builtin_property(
            p,
            kind,
            key,
            group,
            label,
            PropertyValue::Bool(false),
            None,
            None,
            None,
        );
    }
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    if !CameraRequest::render_points(effect).map_err(|e| invalid(effect, e))? {
        // The independent camera track remains usable after the source
        // measurement has changed or the diagnostic overlay has been hidden.
        return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
    }
    let projected = CameraRequest::projected(effect).map_err(|e| invalid(effect, e))?;
    let record = effect_motion(effect).map_err(|e| invalid(effect, e))?.ok_or_else(|| {
        EffectGraphBuildError::ResourceUnavailable {
            effect_key: effect.effect_type.key(),
            effect_id: effect.id,
            parameter_id: builtin_parameter_id(&effect.effect_type, "render_points"),
            recovery: EffectResourceRecovery::AuthorEdit,
            reason: "analyze the original clip before rendering camera tracks".into(),
        }
    })?;
    let bytes = record.retained_bytes_estimate();
    let ids =
        ["point_size", "target_size"].map(|name| builtin_parameter_id(&effect.effect_type, name));
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let MotionAnalysis::Camera(camera) = record.tracks() else {
                return Err(invalid(effect, "unexpected camera analysis payload"));
            };
            let frames = camera.frames();
            let (time, measured) = playback_times(
                &context,
                frames[0].time(),
                frames[frames.len() - 1].time(),
                record.end(),
            )
            .ok_or_else(|| invalid(effect, "camera measurements do not cover this frame"))?;
            let index = camera
                .frame_index(measured)
                .ok_or_else(|| invalid(effect, "missing camera frame"))?;
            let sizes = ids.each_ref().map(|id| effect.evaluate_f32_parameter(id, time, 100.));
            if let Some(grade) = PointTrailsGrade::camera(camera, index, projected, sizes)
                .map_err(|err| invalid(effect, err))?
            {
                graph.append_unary(EffectRenderOp::PointTrails {
                    grade: Arc::new(grade.with_source(record.source())),
                });
            }
            Ok(())
        }))
        .with_retained_resource_bytes(bytes),
    )
}
