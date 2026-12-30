//! Bake a measured surface onto a different media clip. The result is a
//! self-contained effect, with no dependency on the original analysis job.

mod projection;
#[cfg(test)]
mod tests;

use glam::DVec2;
use mondrian_core::{
    AnimationChannelValue, ClipId, Keyframe, MondrianError, PropertyHost, PropertyMutation,
    ResolvedPictureGeometry, Result, TimelineTime,
};
use mondrian_effects::{
    tracking::planar::{PlanarMode, PlanarTracks},
    CornerPinGrade, EffectNode, EffectType,
};
use mondrian_timeline::{Clip, Sequence};
use projection::Projection;

fn invalid(reason: impl ToString) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "planar_track_transfer".into(),
        reason: reason.to_string(),
    }
}

/// Sampling geometry is the full encoded input, never the tracking proxy.
pub(super) struct TransferRequest<'a> {
    pub(super) source: ClipId,
    pub(super) target: ClipId,
    pub(super) source_picture: ResolvedPictureGeometry,
    pub(super) target_picture: ResolvedPictureGeometry,
    pub(super) tracks: &'a PlanarTracks,
    pub(super) tracker: &'a EffectNode,
}

pub(super) struct TransferPlan {
    pub(super) effect: EffectNode,
    pub(super) count: usize,
    pub(super) label: String,
}

struct Pair<'a> {
    source: &'a Clip,
    target: &'a Clip,
    track_name: &'a str,
}

fn pair(sequence: &Sequence, source: ClipId, target: ClipId) -> Result<Pair<'_>> {
    if source == target {
        return Err(invalid("A plane needs a different destination clip"));
    }
    let media = |id| {
        sequence
            .video_tracks
            .iter()
            .find_map(|track| {
                let clip =
                    track.clips.iter().find(|c| c.id == id && c.media_asset_id().is_some())?;
                Some((track, clip))
            })
            .ok_or_else(|| invalid("Surface transfer needs two file-backed video clips"))
    };
    let (_, source) = media(source)?;
    let (track, target) = media(target)?;
    if track.is_locked {
        return Err(MondrianError::TrackLocked { track_id: track.id.to_string() });
    }
    if source.position.max(target.position) >= source.end_position()?.min(target.end_position()?) {
        return Err(invalid("Surface transfer clips do not overlap"));
    }
    Ok(Pair { source, target, track_name: &track.name })
}

/// No media I/O or trajectory reconstruction in the Inspector.
pub(super) fn can_transfer(sequence: &Sequence, source: ClipId, target: ClipId) -> bool {
    pair(sequence, source, target).is_ok()
}

// The file clock has already selected each measured picture. Transfer only
// on visual owner clocks, so source and target can have unrelated time maps.
#[derive(Clone, Copy)]
struct Times {
    source: TimelineTime,
    target: TimelineTime,
}

impl Pair<'_> {
    fn grid(&self, tracks: &PlanarTracks) -> Result<Vec<Times>> {
        let samples = tracks.samples();
        let out = self.source.clip_time_out()?;
        if samples[0].time != self.source.clip_time_in
            || samples.last().is_none_or(|s| s.time >= out)
        {
            return Err(invalid(
                "Planar evidence does not match the source clip interval",
            ));
        }
        let start = self
            .source
            .timeline_to_clip_time(self.source.position.max(self.target.position))?;
        let end = self
            .source
            .timeline_to_clip_time(self.source.end_position()?.min(self.target.end_position()?))?;
        let mut times = Vec::with_capacity(samples.len() + 1);
        let mut add = |source| -> Result<()> {
            let timeline = self.source.clip_to_timeline_time(source)?;
            let target = self.target.timeline_to_clip_time(timeline)?;
            times.push(Times { source, target });
            Ok(())
        };
        add(start)?;
        for row in samples.iter().filter(|s| s.time > start && s.time < end) {
            add(row.time)?;
        }
        // One terminal key defines the limit from the left for a fractional
        // cut. Both output formats then hold their outer values.
        add(end)?;
        Ok(times)
    }

    fn label(&self) -> String {
        let label = self
            .target
            .label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| format!("Clip {}", self.target.id), str::to_owned);
        format!("{} · {label}", self.track_name)
    }
}

pub(super) fn plan_transfer(
    sequence: &Sequence,
    request: TransferRequest<'_>,
    mut effect: EffectNode,
) -> Result<TransferPlan> {
    let pair = pair(sequence, request.source, request.target)?;
    let grid = pair.grid(request.tracks)?;
    let projection = Projection::new(request.source_picture, request.target_picture)?;
    let smoothing = EffectType::PlanarTracker.parameter_id("smoothing").map_err(invalid)?;
    let mut rows = Vec::with_capacity(grid.len());
    for times in &grid {
        let Some(mondrian_core::PropertyValue::Float(radius)) =
            request.tracker.evaluate_parameter(&smoothing, times.source)
        else {
            return Err(invalid("Missing planar smoothing control"));
        };
        let pose = request.tracks.pose_at(times.source, radius).map_err(invalid)?;
        let nodes = projection.project(&pair, *times, pose)?;
        rows.push((times.target, nodes));
    }
    if !rows[..rows.len() - 1]
        .iter()
        .any(|(_, nodes)| projection::intersects_frame(nodes))
    {
        return Err(invalid("The tracked surface lies outside the destination at every sample. Move or scale the destination clip to cover the surface before baking."));
    }
    match request.tracks.request().mode {
        PlanarMode::Mesh => write_mesh(&mut effect, rows)?,
        PlanarMode::Plane | PlanarMode::Point => {
            write_corners(&mut effect, rows, projection.target_size)?
        }
    }
    Ok(TransferPlan { effect, count: grid.len(), label: pair.label() })
}

fn write_mesh(effect: &mut EffectNode, rows: Vec<(TimelineTime, [DVec2; 9])>) -> Result<()> {
    use mondrian_effects::tracking::baked_mesh::BakedMesh;
    if effect.effect_type != EffectType::PlanarTracker {
        return Err(invalid("Expected a baked planar effect"));
    }
    effect.set_static_value_by_parameter(
        &EffectType::PlanarTracker.parameter_id("mode").map_err(invalid)?,
        mondrian_core::PropertyValue::Enum("mesh".into()),
    )?;
    let samples = rows
        .into_iter()
        .map(|(time, nodes)| (time, nodes.map(|p| p.as_vec2().to_array())))
        .collect();
    BakedMesh::new(samples)
        .map_err(invalid)?
        .store_in_effect(effect)
        .map_err(invalid)
}

fn write_corners(
    effect: &mut EffectNode,
    rows: Vec<(TimelineTime, [DVec2; 9])>,
    size: DVec2,
) -> Result<()> {
    if effect.effect_type != EffectType::CornerPin {
        return Err(invalid("Expected a corner pin effect"));
    }
    let mut pins = Vec::with_capacity(rows.len());
    let mut prior = None;
    for (time, nodes) in rows {
        let pin = corner_pin(nodes, size)?;
        let [a, b, c, d] = pin.corners().map(|p| DVec2::from_array(p.map(f64::from)));
        let next = [a, b, d, c];
        check_interval(prior.unwrap_or(next), next)?;
        prior = Some(next);
        pins.push((time, pin.corners()));
    }
    let names = [
        "top_left_x",
        "top_left_y",
        "top_right_x",
        "top_right_y",
        "bottom_left_x",
        "bottom_left_y",
        "bottom_right_x",
        "bottom_right_y",
    ];
    // Stage one complete scalar channel at a time. Keep the other seven
    // in compact coordinate form until their mutations are applied.
    for (i, name) in names.into_iter().enumerate() {
        let keyframes = pins
            .iter()
            .map(|&(time, corners)| {
                let value = corners[i / 2][i % 2];
                vec![Keyframe::linear(
                    time,
                    AnimationChannelValue::Number(f64::from(value)),
                )]
            })
            .collect();
        effect.apply_property_mutation(PropertyMutation::PasteCompleteKeyframes {
            path: EffectType::CornerPin.property_path(name),
            keyframes,
        })?;
    }
    Ok(())
}

// Tracking positions address pixel edges. CornerPin's unit square spans
// the centers of the outermost pixels. Conjugate the *whole homography*
// between conventions. Shifting its corners would also shift identity.
fn corner_pin(nodes: [DVec2; 9], size: DVec2) -> Result<CornerPinGrade> {
    let corner = |i: usize| nodes[i].as_vec2().to_array();
    let edges = CornerPinGrade::new(corner(0), corner(2), corner(6), corner(8)).map_err(invalid)?;
    let (width, height) = (size.x as u32, size.y as u32);
    let [a, b, c, d, e, f, g, h, _] = edges
        .homography(width, height)
        .ok_or_else(|| invalid("Destination edges do not define a projective surface"))?;
    let span = size - DVec2::ONE;
    let center = |uv: DVec2| -> Result<[f32; 2]> {
        let p = (uv * span + DVec2::splat(0.5)) / size;
        let w = g * p.x + h * p.y + 1.;
        if !w.is_finite() || w <= 1e-10 {
            return Err(invalid("Destination surface has a projective horizon"));
        }
        let q = DVec2::new(a * p.x + b * p.y + c, d * p.x + e * p.y + f) / w;
        Ok(((q * size - DVec2::splat(0.5)) / span).as_vec2().to_array())
    };
    let grade = CornerPinGrade::new(
        center(DVec2::ZERO)?,
        center(DVec2::X)?,
        center(DVec2::Y)?,
        center(DVec2::ONE)?,
    )
    .map_err(invalid)?;
    let inverse = grade
        .inverse_homography(width, height)
        .ok_or_else(|| invalid("Destination surface cannot be inverted"))?;
    if !inverse.into_iter().all(|v| (v as f32).is_finite()) {
        return Err(invalid("Unrepresentable destination pin transform"));
    }
    Ok(grade)
}

// A positive area at both keys does not guarantee a valid interpolated
// quadrilateral. The cross product of two linearly changing edges is a
// quadratic, so its endpoints and interior minimum suffice for each turn.
fn check_interval(a: [DVec2; 4], b: [DVec2; 4]) -> Result<()> {
    let orientation = (a[1] - a[0]).perp_dot(a[3] - a[0]).signum();
    for i in 0..4 {
        let edges = |p: [DVec2; 4]| (p[(i + 1) % 4] - p[i], p[(i + 3) % 4] - p[i]);
        let (x, y) = edges(a);
        let (u, v) = edges(b);
        let (dx, dy) = (u - x, v - y);
        let quadratic = orientation * dx.perp_dot(dy);
        let linear = orientation * (x.perp_dot(dy) + dx.perp_dot(y));
        let constant = orientation * x.perp_dot(y);
        let mut minimum = constant.min(orientation * u.perp_dot(v));
        if quadratic > 0. {
            let t = (-linear / (2. * quadratic)).clamp(0., 1.);
            minimum = minimum.min(constant + t * (linear + t * quadratic));
        }
        if !minimum.is_finite() || minimum <= 1e-8 {
            return Err(invalid("Surface crosses or collapses between baked frames"));
        }
    }
    Ok(())
}
