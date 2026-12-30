//! Prepared point tracking displays the measured evidence without opening media.
use super::{
    builtin_parameter_id, define_builtin_enum_property, define_builtin_property,
    EffectGraphBuildError, EffectResourceRecovery, PreparedEffectEvaluator,
};
use crate::{
    tracking::trajectories::{effect_tracks, TrackRequest, MAX_TRACK_FRAMES},
    EffectNode, EffectRenderOp, EffectType, PointTrailsGrade,
};
use mondrian_core::automation::{ParameterEnumOption, PropertyBag, PropertyValue};
use std::sync::Arc;

const GROUP: &str = "点跟踪";
const KIND: EffectType = EffectType::PointTracker;

pub(super) fn define_properties(properties: &mut PropertyBag) {
    for (key, name, default, min, max) in [
        ("count", "跟踪点数", 1, 1., 10.),
        ("search_radius", "搜索范围", 40, 4., 200.),
    ] {
        define_builtin_property(
            properties,
            &KIND,
            key,
            GROUP,
            name,
            PropertyValue::Int(default),
            Some(min),
            Some(max),
            Some(1.),
        );
    }
    define_builtin_enum_property(
        properties,
        &KIND,
        "match_mode",
        GROUP,
        "匹配方式",
        "full_pixel",
        [
            ("full_pixel", "全像素"),
            ("luminance", "亮度"),
            ("chroma", "色度"),
        ]
        .into_iter()
        .map(|(option, name)| {
            ParameterEnumOption::new(
                option,
                name,
                format!("mondrian.effect.point_tracker.match_mode.{option}"),
            )
        })
        .collect(),
    );
    define_builtin_property(
        properties,
        &KIND,
        "smoothing",
        GROUP,
        "平滑",
        PropertyValue::Float(0.),
        Some(0.),
        Some(100.),
        Some(1.),
    );
    define_builtin_property(
        properties,
        &KIND,
        "reference_frame",
        GROUP,
        "参考帧",
        PropertyValue::Int(0),
        Some(0.),
        Some((MAX_TRACK_FRAMES - 1) as f64),
        Some(1.),
    );
    define_builtin_property(
        properties,
        &KIND,
        "show_tracks",
        GROUP,
        "显示轨迹",
        PropertyValue::Bool(true),
        None,
        None,
        None,
    );
}

fn invalid(effect: &EffectNode, reason: impl ToString) -> EffectGraphBuildError {
    EffectGraphBuildError::InvalidAuthorState {
        effect_key: KIND.key(),
        effect_id: effect.id,
        reason: reason.to_string(),
    }
}

pub(super) fn prepare(
    effect: &EffectNode,
) -> Result<PreparedEffectEvaluator, EffectGraphBuildError> {
    // Hidden measurements are authoring data only. Baking has already written
    // independent keys, so rendering the source no longer requires this record.
    if !TrackRequest::show_tracks(effect).map_err(|e| invalid(effect, e))? {
        return Ok(PreparedEffectEvaluator::new(Arc::new(|_, _, _| Ok(()))));
    }
    let analysis = effect_tracks(effect).map_err(|e| invalid(effect, e))?.ok_or_else(|| {
        EffectGraphBuildError::ResourceUnavailable {
            effect_key: KIND.key(),
            effect_id: effect.id,
            parameter_id: builtin_parameter_id(&KIND, "show_tracks"),
            recovery: EffectResourceRecovery::AuthorEdit,
            reason: "this clip needs point tracking analysis".to_owned(),
        }
    })?;
    let smoothing = TrackRequest::smoothing_radius(effect).map_err(|e| invalid(effect, e))?;
    let retained = analysis.retained_bytes_estimate();
    Ok(
        PreparedEffectEvaluator::new(Arc::new(move |effect, context, graph| {
            let tracks = analysis.tracks();
            let rows = tracks.samples();
            let start = rows[0].time;
            let end = analysis.end();
            // A topology probe can precede a trimmed clip. The final measurement
            // covers the remaining fraction of the final presentation frame.
            let time = if context.time == mondrian_core::TimelineTime::ZERO
                && !(start..end).contains(&context.time)
            {
                start
            } else if !(start..end).contains(&context.time) {
                return Err(invalid(
                    effect,
                    "point tracking does not cover this clip time",
                ));
            } else {
                context.time.min(rows[rows.len() - 1].time)
            };
            if let Some(geometry) =
                PointTrailsGrade::new(tracks, time, smoothing).map_err(|e| invalid(effect, e))?
            {
                graph.append_unary(EffectRenderOp::PointTrails {
                    grade: Arc::new(geometry.with_source(analysis.source())),
                });
            }
            Ok(())
        }))
        .with_retained_resource_bytes(retained),
    )
}
