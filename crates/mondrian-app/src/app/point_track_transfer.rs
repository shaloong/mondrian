//! Plan an atomic edit to the target clip's intrinsic placement curves.
//!
//! The caller revalidates analysis evidence against the source, then passes
//! the complete plan to `AppState::mutate_clip_properties` in one transaction.
use super::SelectedClipRef;
use glam::{DAffine2, DMat2, DVec2};
use mondrian_core::{
    AnimationChannelValue, ClipId, Keyframe, MondrianError, PropertyMutation,
    ResolvedPictureGeometry, Result, TimelineTime,
};
use mondrian_effects::tracking::{trajectories::PointTracks, PointMatch};
use mondrian_timeline::{clip::Transform2D, Clip, Sequence};

#[cfg(test)]
mod tests;

pub(super) struct TransferRequest<'a> {
    pub(super) source: ClipId,
    pub(super) target: ClipId,
    pub(super) tracks: &'a PointTracks,
    /// Full encoded picture, with the placement's effective SAR and orientation.
    pub(super) source_picture: ResolvedPictureGeometry,
    pub(super) smoothing: u8,
}

pub(super) struct TransferPlan {
    pub(super) target: SelectedClipRef,
    pub(super) mutations: Vec<PropertyMutation>,
    pub(super) sample_count: usize,
}

fn invalid(reason: &str) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "point_track_transfer".into(),
        reason: reason.into(),
    }
}

struct Pair<'a> {
    source: &'a Clip,
    target: &'a Clip,
    selection: SelectedClipRef,
}

fn pair(sequence: &Sequence, source: ClipId, target: ClipId) -> Result<Pair<'_>> {
    if source == target {
        return Err(invalid("Motion transfer requires two different clips"));
    }
    let video = |id: ClipId| {
        let missing = || MondrianError::ClipNotFound { clip_id: id.to_string() };
        let location = sequence.clip_track_location(id).ok_or_else(missing)?;
        if !location.is_video_track {
            return Err(invalid("Motion transfer requires two video clips"));
        }
        Ok((sequence.find_clip(id).ok_or_else(missing)?, location))
    };
    let (source, _) = video(source)?;
    let (target, location) = video(target)?;
    if location.is_locked {
        return Err(MondrianError::TrackLocked { track_id: location.track_id.to_string() });
    }
    if source.media_asset_id().is_none()
        || target.is_adjustment_layer()
        || target.is_nested_sequence()
    {
        return Err(invalid(
            "Motion transfer requires a media source and a transformable target",
        ));
    }
    if source.position.max(target.position) >= source.end_position()?.min(target.end_position()?) {
        return Err(invalid("Clips do not overlap"));
    }
    if target.transform.has_placement_animation() {
        return Err(invalid("Target transform already owns animation"));
    }
    Ok(Pair {
        source,
        target,
        selection: SelectedClipRef {
            track_id: location.track_id,
            is_video_track: true,
            clip_id: target.id,
        },
    })
}

/// Cheap structural availability. Observation replay is deferred until the
/// explicit action, avoiding a per-paint scan of the analysis evidence.
pub(super) fn can_transfer(sequence: &Sequence, source: ClipId, target: ClipId) -> bool {
    pair(sequence, source, target).is_ok()
}

impl Pair<'_> {
    /// Both the input sample clock and the returned timestamps live in the
    /// source's visual author domain, independent of its media time map.
    fn sample_times(&self, tracks: &PointTracks) -> Result<Vec<TimelineTime>> {
        let samples = tracks.samples();
        let first = samples[0].time;
        let last = samples[samples.len() - 1].time;
        if first < self.source.clip_time_in || last >= self.source.clip_time_out()? {
            return Err(invalid("Motion evidence lies outside its source placement"));
        }
        let start = self.source.timeline_to_clip_time(self.target.position)?.max(first);
        let exclusive_end = self.source.timeline_to_clip_time(self.target.end_position()?)?;
        let finish = exclusive_end.min(last);
        if start > finish || start >= exclusive_end {
            return Err(invalid("Target does not overlap the measured interval"));
        }
        // Interpolated boundaries need observations on both sides. A lost point
        // must not silently change the set being transferred partway through.
        let left = samples.partition_point(|s| s.time <= start) - 1;
        let right = samples.partition_point(|s| s.time < finish);
        if samples[left..=right]
            .iter()
            .any(|s| s.observations.iter().any(|p| matches!(p, PointMatch::Lost(_))))
        {
            return Err(invalid("A point was lost in the required motion interval"));
        }
        let mut times = Vec::with_capacity(right - left + 1);
        times.push(start);
        times.extend(samples[left + 1..].iter().take_while(|s| s.time < finish).map(|s| s.time));
        // A key at a subframe out-point controls interpolation right up to the
        // half-open edge. The ordinary curve evaluator holds both outer values.
        if finish != start {
            times.push(finish);
        }
        Ok(times)
    }
}

/// Fit on the encoded axes in square units, *then* apply the same interpreted
/// orientation as the renderer. Rotation and reflection include their offsets.
struct Projection {
    aspect: f64,
    display: DAffine2,
}

impl Projection {
    fn new(picture: ResolvedPictureGeometry, tracks: &PointTracks) -> Self {
        let encoded = picture.encoded_resolution();
        let sar = picture.sample_aspect_ratio().to_f64();
        let step = f64::from(encoded.height) / f64::from(tracks.raster()[1]);
        let [a, b, tx, c, d, ty] = picture.source_to_display_affine().map(f64::from);
        let display_from_encoded = DAffine2::from_cols_array(&[a, c, b, d, tx, ty]);
        Self {
            aspect: f64::from(encoded.width) * sar / f64::from(encoded.height),
            display: display_from_encoded * DAffine2::from_scale(DVec2::new(step / sar, step)),
        }
    }

    fn placement(&self, source: &Clip, time: TimelineTime) -> Result<DAffine2> {
        let matrix = source.transform.evaluate_matrix(time);
        // Match compositor inversion admission, before the analysis-raster
        // change of basis whose unit depends on the analysis resolution.
        let det = matrix.determinant();
        if !matrix.is_finite() || !det.is_finite() || det.abs() <= 1e-6 {
            return Err(invalid("Source transform cannot be inverted"));
        }
        Ok(DAffine2::from_mat3(matrix.as_dmat3()) * self.display)
    }
}

#[derive(Clone, Copy)]
struct Placement {
    position: DVec2,
    scale: DVec2,
    degrees: f64,
}

impl Placement {
    fn target(target: &Clip) -> Self {
        let time = target.clip_time_in;
        Self {
            position: target.transform.get_position(time).as_dvec2(),
            scale: target.transform.get_scale(time).as_dvec2(),
            degrees: f64::from(target.transform.get_rotation_degrees(time)),
        }
    }

    /// Left-multiply the target by a sequence-space delta. Its anchor (including
    /// animation), media orientation and native extent remain to the right of
    /// this product. Factor out the original signed scale before decomposing.
    fn moved(self, delta: DAffine2) -> Result<Self> {
        let basis = delta.matrix2 * DMat2::from_angle(self.degrees.to_radians());
        let x = basis.x_axis;
        let y = basis.y_axis;
        let area = x.length() * y.length();
        if !delta.is_finite() || !area.is_finite() || area == 0. || x.dot(y).abs() > 1e-6 * area {
            return Err(invalid("Motion requires shear or a singular transform"));
        }
        Ok(Self {
            position: delta.transform_point2(self.position),
            scale: self.scale * DVec2::new(x.length(), y.length().copysign(basis.determinant())),
            degrees: x.y.atan2(x.x).to_degrees(),
        })
    }

    fn validate(self) -> Result<()> {
        let scale = self.scale.as_vec2();
        let det = scale.x * scale.y;
        if !self.position.as_vec2().is_finite()
            || !(self.degrees as f32).is_finite()
            || !det.is_finite()
            || det.abs() <= 1e-6
        {
            return Err(invalid("Result does not fit a renderable clip transform"));
        }
        Ok(())
    }
}

/// A full channel group uses one logical identity, including both vector lanes.
fn group<const N: usize>(
    time: TimelineTime,
    values: [f64; N],
) -> Vec<Keyframe<AnimationChannelValue>> {
    let key = Keyframe::linear(time, AnimationChannelValue::Number(0.));
    values
        .into_iter()
        .map(|value| Keyframe {
            value: AnimationChannelValue::Number(value),
            ..key.clone()
        })
        .collect()
}

fn batch(path: &str, keyframes: Vec<Vec<Keyframe<AnimationChannelValue>>>) -> PropertyMutation {
    PropertyMutation::PasteCompleteKeyframes { path: path.into(), keyframes }
}

/// Unwrap outwards from the reference. Preserve explicit full rotations
/// authored on the source, even when one sample interval spans a full turn.
fn unwrap_angles<'a>(
    samples: impl Iterator<Item = (&'a TimelineTime, &'a mut Placement)>,
    source: &Transform2D,
    reference: TimelineTime,
    mut guide: f64,
) {
    let mut prior = f64::from(source.get_rotation_degrees(reference));
    for (&time, key) in samples {
        let current = f64::from(source.get_rotation_degrees(time));
        guide += current - prior;
        key.degrees += 360. * ((guide - key.degrees) / 360.).round();
        guide = key.degrees;
        prior = current;
    }
}

pub(super) fn plan_transfer(
    sequence: &Sequence,
    request: TransferRequest<'_>,
) -> Result<TransferPlan> {
    let TransferRequest { source, target, tracks, source_picture, smoothing } = request;
    let pair = pair(sequence, source, target)?;
    let original = Placement::target(pair.target);
    original.validate()?;
    let source = pair.source;
    let times = pair.sample_times(tracks)?;
    let projection = Projection::new(source_picture, tracks);
    let reference = tracks.samples()[tracks.request().reference].time;
    let inverse = projection.placement(source, reference)?.inverse();
    let mut keys = Vec::with_capacity(times.len());
    for &time in &times {
        let motion = tracks.motion_at(time, projection.aspect, smoothing).ok_or_else(|| {
            invalid("Insufficient consistent observations for the requested motion")
        })?;
        let placement = if time == reference {
            original
        } else {
            let measured = DAffine2::from_scale_angle_translation(
                DVec2::splat(motion.scale),
                motion.angle,
                DVec2::from_array(motion.translation),
            );
            original.moved(projection.placement(source, time)? * measured * inverse)?
        };
        keys.push(placement);
    }
    let split = times.partition_point(|&t| t < reference);
    let (before, after) = keys.split_at_mut(split);
    unwrap_angles(
        times[..split].iter().zip(before).rev(),
        &source.transform,
        reference,
        original.degrees,
    );
    unwrap_angles(
        times[split..].iter().zip(after),
        &source.transform,
        reference,
        original.degrees,
    );
    let mut positions = Vec::with_capacity(times.len());
    let mut scales = Vec::with_capacity(times.len());
    let mut rotations = Vec::with_capacity(times.len());
    for (&time, placement) in times.iter().zip(keys) {
        placement.validate()?;
        let owner = pair.target.timeline_to_clip_time(source.clip_to_timeline_time(time)?)?;
        positions.push(group(owner, placement.position.to_array()));
        scales.push(group(owner, placement.scale.to_array()));
        rotations.push(group(owner, [placement.degrees]));
    }
    Ok(TransferPlan {
        target: pair.selection,
        mutations: vec![
            batch(Transform2D::POSITION_PATH, positions),
            batch(Transform2D::SCALE_PATH, scales),
            batch(Transform2D::ROTATION_PATH, rotations),
        ],
        sample_count: times.len(),
    })
}
