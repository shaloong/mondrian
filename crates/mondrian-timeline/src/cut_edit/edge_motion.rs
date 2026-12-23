//! Shared exact source and placement constraints for trim, roll and slide.
use super::{locked_error, overflow, CutEditError};
use crate::{clip::TrimEdge, Clip, Sequence};
use mondrian_core::{ClipId, TimelineTime};
use std::collections::HashMap;

/// One active edit's intended motion per original Clip.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct EdgeMotion {
    pub(super) in_edge: bool,
    pub(super) out_edge: bool,
    /// Slide moves selected placements as-is. Neighbour edges remain
    /// source-anchored to the original Sequence time instead.
    pub(super) translate: bool,
}

impl EdgeMotion {
    fn for_edge(edge: TrimEdge) -> Self {
        Self {
            in_edge: edge == TrimEdge::In,
            out_edge: edge == TrimEdge::Out,
            translate: false,
        }
    }

    pub(super) fn insert_edge(&mut self, edge: TrimEdge) -> bool {
        let flag = match edge {
            TrimEdge::In => &mut self.in_edge,
            TrimEdge::Out => &mut self.out_edge,
        };
        let changed = !*flag;
        *flag = true;
        changed
    }
}

pub(super) fn resolve_common_motion(
    sequence: &Sequence,
    motions: &HashMap<ClipId, EdgeMotion>,
    requested: TimelineTime,
    minimum_duration: TimelineTime,
    mut resolve: impl FnMut(&Clip, bool) -> Result<CutSourceExtent, CutEditError>,
) -> Result<TimelineTime, CutEditError> {
    let mut delta = requested;
    for (is_video, track) in sequence
        .video_tracks
        .iter()
        .map(|track| (true, track))
        .chain(sequence.audio_tracks.iter().map(|track| (false, track)))
    {
        for clip in &track.clips {
            let Some(motion) = motions.get(&clip.id).copied() else {
                continue;
            };
            if track.is_locked {
                return Err(locked_error(track));
            }
            let expands = !motion.translate
                && ((motion.in_edge && requested.is_negative())
                    || (motion.out_edge && requested > TimelineTime::ZERO));
            let extent = if expands {
                resolve(clip, is_video)?
            } else {
                CutSourceExtent::ExistingWindow
            };
            let (minimum, maximum) = motion_delta_bounds(clip, motion, minimum_duration, extent)?;
            delta = delta.max(minimum);
            if let Some(maximum) = maximum {
                delta = delta.min(maximum);
            }
        }
    }
    Ok(delta)
}

pub(super) fn prepare_motion_replacements(
    sequence: &Sequence,
    motions: &HashMap<ClipId, EdgeMotion>,
    delta: TimelineTime,
) -> Result<Vec<Clip>, CutEditError> {
    let mut replacements = Vec::with_capacity(motions.len());
    for track in sequence.video_tracks.iter().chain(&sequence.audio_tracks) {
        for clip in &track.clips {
            if let Some(motion) = motions.get(&clip.id).copied() {
                replacements.push(apply_edge_motion(clip, motion, delta)?);
            }
        }
    }
    Ok(replacements)
}

/// Source extent facts captured from the current project and media metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutSourceExtent {
    /// One finite source beginning at zero, measured in source time.
    Finite(TimelineTime),
    /// Offline or unprobed source: its committed source window is known, but
    /// no extension beyond its current upper source coordinate is proven.
    ExistingWindow,
    /// Generated or single-picture content has no finite source-time limit.
    Timeless,
}

/// Calculate one shared, exact trim displacement range. Both the directly
/// dragged edge and the outer edges of a Roll or Slide use this contract.
pub fn trim_edge_delta_bounds(
    clip: &Clip,
    edge: TrimEdge,
    minimum_duration: TimelineTime,
    extent: CutSourceExtent,
) -> Result<(TimelineTime, Option<TimelineTime>), CutEditError> {
    motion_delta_bounds(clip, EdgeMotion::for_edge(edge), minimum_duration, extent)
}

fn motion_delta_bounds(
    clip: &Clip,
    motion: EdgeMotion,
    minimum_duration: TimelineTime,
    extent: CutSourceExtent,
) -> Result<(TimelineTime, Option<TimelineTime>), CutEditError> {
    if minimum_duration <= TimelineTime::ZERO || clip.duration <= TimelineTime::ZERO {
        return Err(CutEditError::InvalidRequest {
            reason: "cut edit requires positive placement and minimum durations".to_owned(),
        });
    }
    let duration_room = overflow(clip.duration.checked_sub(clip.duration.min(minimum_duration)))?;
    if motion.translate {
        return Ok((
            overflow(TimelineTime::ZERO.checked_sub(clip.position))?,
            None,
        ));
    }
    let source_bounds = source_window_in_sequence_time(clip, extent)?;
    let mut minimum = overflow(TimelineTime::ZERO.checked_sub(if motion.in_edge {
        clip.position
    } else {
        duration_room
    }))?;
    let mut maximum = if motion.in_edge && !motion.out_edge {
        Some(duration_room)
    } else {
        None
    };

    if motion.in_edge {
        if let Some((start, _)) = source_bounds {
            minimum = minimum.max(overflow(start.checked_sub(clip.position))?);
        }
        // Audio automation and processing scopes preserve their authored
        // origins. A trim may restore time already owned by each scope.
        for component in &clip.audio_components {
            let room = component.local_time_in.min(component.processing.scope_in);
            minimum = minimum.max(overflow(TimelineTime::ZERO.checked_sub(room))?);
        }
    }
    if motion.out_edge
        && let Some((_, source_end)) = source_bounds
    {
        let end = overflow(clip.end_position())?;
        maximum = Some(overflow(source_end.checked_sub(end))?);
    }
    Ok((minimum, maximum))
}

fn source_window_in_sequence_time(
    clip: &Clip,
    extent: CutSourceExtent,
) -> Result<Option<(TimelineTime, TimelineTime)>, CutEditError> {
    // Generated content carries a placement-local map for author time but
    // no physical source window. Its time can legitimately precede the
    // original placement after a trim extension.
    if clip.media_asset_id().is_none() && !clip.is_nested_sequence() {
        return Ok(None);
    }
    let origin = clip.source_origin();
    let terminal = overflow(clip.source_terminal_boundary())?;
    let upper = match extent {
        CutSourceExtent::Finite(upper) => upper,
        CutSourceExtent::ExistingWindow => origin.max(terminal),
        CutSourceExtent::Timeless => return Ok(None),
    };
    if clip.source_time_scale().numerator() == 0 {
        // An unchanged valid held sample can be repeated indefinitely. An
        // offline hold has no new source demand as its placement extends.
        let available = match extent {
            CutSourceExtent::ExistingWindow => match clip.source_sampling_boundary() {
                mondrian_core::SourceSamplingBoundary::Covering => !origin.is_negative(),
                mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                    origin > TimelineTime::ZERO
                }
            },
            _ => match clip.source_sampling_boundary() {
                mondrian_core::SourceSamplingBoundary::Covering => {
                    origin >= TimelineTime::ZERO && origin < upper
                }
                mondrian_core::SourceSamplingBoundary::StrictPredecessor => {
                    origin > TimelineTime::ZERO && origin <= upper
                }
            },
        };
        if available {
            return Ok(None);
        }
    } else if origin.min(terminal) >= TimelineTime::ZERO && origin.max(terminal) <= upper {
        let first = overflow(clip.source_to_timeline_time(TimelineTime::ZERO))?;
        let last = overflow(clip.source_to_timeline_time(upper))?;
        return Ok(Some((first.min(last), first.max(last))));
    }
    Err(CutEditError::InvalidRequest {
        reason: "Clip's current source sample window exceeds the admitted extent".to_owned(),
    })
}

/// Prepare one trimmed replacement Clip for an exact edge gesture.
/// A source-constrained no-op returns None; existing sub-frame placements
/// need not be lengthened to satisfy the caller's minimum-duration policy.
pub fn prepare_trimmed_clip_at_time(
    original: &Clip,
    edge: TrimEdge,
    target: TimelineTime,
    minimum_duration: TimelineTime,
    extent: CutSourceExtent,
) -> Result<Option<Clip>, CutEditError> {
    let (minimum, maximum) = trim_edge_delta_bounds(original, edge, minimum_duration, extent)?;
    let current = match edge {
        TrimEdge::In => original.position,
        TrimEdge::Out => overflow(original.end_position())?,
    };
    let mut delta = overflow(target.checked_sub(current))?.max(minimum);
    if let Some(maximum) = maximum {
        delta = delta.min(maximum);
    }
    if delta.is_zero() {
        return Ok(None);
    }
    Ok(Some(apply_edge_motion(
        original,
        EdgeMotion::for_edge(edge),
        delta,
    )?))
}

fn apply_edge_motion(
    original: &Clip,
    motion: EdgeMotion,
    delta: TimelineTime,
) -> Result<Clip, CutEditError> {
    let mut updated = original.clone();
    if motion.translate {
        updated.position = overflow(original.position.checked_add(delta))?;
    } else {
        let start_delta = if motion.in_edge {
            delta
        } else {
            TimelineTime::ZERO
        };
        let end_delta = if motion.out_edge {
            delta
        } else {
            TimelineTime::ZERO
        };
        let duration_delta = overflow(end_delta.checked_sub(start_delta))?;
        updated.duration = overflow(original.duration.checked_add(duration_delta))?;
        if motion.in_edge {
            let new_start = overflow(original.position.checked_add(delta))?;
            let source = overflow(original.timeline_to_source_time(new_start))?;
            updated.clip_time_in = overflow(original.timeline_to_clip_time(new_start))?;
            overflow(updated.shift_audio_component_in(delta))?;
            updated.position = new_start;
            overflow(updated.set_source_origin(source))?;
        }
    }
    overflow(updated.validate_time_state())?;
    Ok(updated)
}
