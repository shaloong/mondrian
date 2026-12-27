use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::preview) enum DecodedTemporalCandidate {
    Before,
    After,
}

pub(in crate::preview) fn select_decoded_temporal_candidate(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> Option<(DecodedTemporalCandidate, DecodedTemporalExtent)> {
    let before = before.map(|extent| {
        after.map_or(extent, |successor| {
            extent.with_successor(successor.start_pts)
        })
    });
    if let Some(extent) = before.filter(|extent| extent.covers(requested_pts)) {
        return Some((DecodedTemporalCandidate::Before, extent));
    }
    if let Some(extent) = after.filter(|extent| extent.covers(requested_pts)) {
        return Some((DecodedTemporalCandidate::After, extent));
    }

    match access_mode {
        PreviewDecodeAccessMode::ScrubCursor => match (before, after) {
            (Some(before), Some(after)) => {
                if before.distance_to(requested_pts) <= after.distance_to(requested_pts) {
                    Some((DecodedTemporalCandidate::Before, before))
                } else {
                    Some((DecodedTemporalCandidate::After, after))
                }
            }
            (Some(before), None) => Some((DecodedTemporalCandidate::Before, before)),
            (None, Some(after)) => Some((DecodedTemporalCandidate::After, after)),
            (None, None) => None,
        },
        PreviewDecodeAccessMode::PlaybackCursor
        | PreviewDecodeAccessMode::RandomAccessStillFrame => None,
    }
}

pub(in crate::preview) fn duration_only_selection_is_unconfirmed(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> bool {
    access_mode != PreviewDecodeAccessMode::ScrubCursor
        && after.is_none()
        && before.is_some_and(|extent| {
            requested_pts > extent.start_pts
                && !extent.source.confirms_interval()
                && extent.covers(requested_pts)
        })
}

pub(in crate::preview) fn retained_selection_is_exact_and_confirmed(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> bool {
    !duration_only_selection_is_unconfirmed(requested_pts, access_mode, before, after)
        && select_decoded_temporal_candidate(requested_pts, access_mode, before, after)
            .is_some_and(|(_, extent)| extent.covers(requested_pts))
}

pub(in crate::preview) fn decoded_temporal_candidate_within_selection_distance(
    selected_extent: DecodedTemporalExtent,
    requested_pts: i64,
    max_select_distance_pts: i64,
) -> bool {
    selected_extent.covers(requested_pts)
        || selected_extent.distance_to(requested_pts) <= max_select_distance_pts
}

pub(super) struct RetainedDecodedFrame(pub(super) ffmpeg::util::frame::video::Video);

impl RetainedDecodedFrame {
    pub(super) fn retain(frame: &ffmpeg::util::frame::video::Video, path: &Path) -> Result<Self> {
        // SAFETY: frame.as_ptr() is valid for this borrow. av_frame_clone
        // creates an independently owned frame and retains every AVBufferRef,
        // including hardware decoder surfaces.
        let retained = unsafe { ffmpeg::ffi::av_frame_clone(frame.as_ptr()) };
        if retained.is_null() {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "FFmpeg could not retain a decoded frame candidate".to_owned(),
            });
        }
        // SAFETY: retained is a fresh av_frame_clone allocation. ffmpeg-next's
        // Video drop calls av_frame_free exactly once for this pointer.
        Ok(Self(unsafe {
            ffmpeg::util::frame::video::Video::wrap(retained)
        }))
    }

    pub(super) fn frame(&self) -> &ffmpeg::util::frame::video::Video {
        &self.0
    }

    pub(super) fn reserved_bytes(&self) -> usize {
        let frame = self.frame();
        #[cfg(target_os = "macos")]
        if let Some(bytes) =
            super::super::native_frame::ffmpeg_cv_pixel_buffer_allocation_bytes(frame)
        {
            return bytes;
        }
        let plane_bytes = (0..frame.planes()).fold(0usize, |total, plane| {
            total.saturating_add(
                frame.stride(plane).saturating_mul(frame.plane_height(plane) as usize),
            )
        });
        if plane_bytes > 0 {
            return plane_bytes;
        }
        // Backends without an allocation-size query may expose no CPU linesize.
        // Keep the existing fallback charge alongside their independent retained
        // surface count; CoreVideo uses its actual allocation size above.
        (frame.width() as usize)
            .saturating_mul(frame.height() as usize)
            .saturating_mul(4)
            .max(1)
    }
}

pub(super) struct RetainedDecodedCandidate {
    pub(super) extent: DecodedTemporalExtent,
    pub(super) frame: RetainedDecodedFrame,
}

impl RetainedDecodedCandidate {
    pub(super) fn retain(
        start_pts: i64,
        frame: &ffmpeg::util::frame::video::Video,
        path: &Path,
    ) -> Result<Self> {
        Ok(Self {
            extent: DecodedTemporalExtent::from_decoded_frame(start_pts, frame),
            frame: RetainedDecodedFrame::retain(frame, path)?,
        })
    }

    pub(super) fn try_clone(&self, path: &Path) -> Result<Self> {
        Ok(Self {
            extent: self.extent,
            frame: RetainedDecodedFrame::retain(self.frame.frame(), path)?,
        })
    }

    pub(super) fn reserved_bytes(&self) -> usize {
        self.frame.reserved_bytes()
    }
}

/// Bounded candidate window around one requested stream PTS.
///
/// Insertion is the sole owner of candidate ordering: regardless of decoder
/// output order it retains the greatest PTS at/before the target and the least
/// PTS after it. Equal-PTS decoded outputs keep the first frame deterministically
/// and record ambiguity so exact access can fail closed after the ready queue is
/// drained. Scrub may still use that deterministic first candidate; its ordinary
/// interval-coverage evidence continues to decide whether the result is Degraded.
pub(super) struct RetainedDecodedCandidateWindow {
    pub(super) target_pts: i64,
    before: Option<RetainedDecodedCandidate>,
    after: Option<RetainedDecodedCandidate>,
    pub(super) duplicate_pts: Option<i64>,
    pub(super) retain_still_predecessors: bool,
    pub(super) draining_software: bool,
}

pub(super) fn advance_decoded_pts_high_water(high_water: &mut Option<i64>, observed_pts: i64) {
    *high_water = Some(high_water.map_or(observed_pts, |current| current.max(observed_pts)));
}

impl RetainedDecodedCandidateWindow {
    pub(super) fn new(target_pts: i64) -> Self {
        Self {
            target_pts,
            before: None,
            after: None,
            duplicate_pts: None,
            retain_still_predecessors: false,
            draining_software: false,
        }
    }

    pub(super) fn confirm_terminal_duration(&mut self, reached_eof: bool, last_pts: Option<i64>) {
        // A packet budget can also end a decode. Only the highest PTS after
        // actual drain can prove the finite duration of the last picture.
        if reached_eof
            && let Some(last) = self.after.as_mut().or(self.before.as_mut())
            && Some(last.extent.start_pts) == last_pts
            && last.extent.source == PreviewTemporalExtentSource::FrameDuration
        {
            last.extent.source = PreviewTemporalExtentSource::TerminalDuration;
        }
    }

    pub(super) fn seed(&mut self, candidate: RetainedDecodedCandidate) {
        self.insert(candidate, false);
    }

    pub(super) fn retained_neighbors<'a>(
        &self,
        retained: impl IntoIterator<Item = &'a RetainedDecodedCandidate>,
    ) -> [Option<&'a RetainedDecodedCandidate>; 2] {
        let mut neighbors = [None::<&RetainedDecodedCandidate>; 2];
        for candidate in retained {
            let pts = candidate.extent.start_pts;
            let after = pts > self.target_pts;
            let slot = &mut neighbors[usize::from(after)];
            if Self::should_replace(after, pts, slot.map(|current| current.extent.start_pts)) {
                *slot = Some(candidate);
            }
        }
        neighbors
    }

    // Both timestamps in a comparison belong to the same side of the target.
    // Equal timestamps keep the first candidate in the original seed order.
    fn should_replace(after: bool, candidate_pts: i64, current_pts: Option<i64>) -> bool {
        current_pts.is_none_or(|current| {
            if after {
                candidate_pts < current
            } else {
                candidate_pts > current
            }
        })
    }

    pub(super) fn observe(
        &mut self,
        frame_pts: i64,
        frame: &ffmpeg::util::frame::video::Video,
        path: &Path,
        pts_high_water: &mut Option<i64>,
    ) -> Result<Option<RetainedDecodedCandidate>> {
        advance_decoded_pts_high_water(pts_high_water, frame_pts);
        // Only clone when this decoded frame can enter the window. During a
        // long-GOP forward scan almost every intermediate frame is outside
        // the retained before/after slots; cloning each one would allocate an
        // AVFrame plus buffer references per candidate for nothing.
        if self.would_retain(frame_pts) {
            return Ok(self.insert(
                RetainedDecodedCandidate::retain(frame_pts, frame, path)?,
                true,
            ));
        }
        // Drain can emit several pictures past the target. Retain the
        // lookahead's nearest successor PTS without another surface.
        if let Some(after) = &mut self.after
            && frame_pts > after.extent.start_pts
        {
            after.extent = after.extent.with_successor(frame_pts);
        }
        Ok(None)
    }

    pub(super) fn would_retain(&self, candidate_pts: i64) -> bool {
        let after = candidate_pts > self.target_pts;
        let slot = if after { &self.after } else { &self.before };
        let current_pts = slot.as_ref().map(|current| current.extent.start_pts);
        current_pts == Some(candidate_pts)
            || Self::should_replace(after, candidate_pts, current_pts)
    }

    pub(super) fn insert(
        &mut self,
        mut candidate: RetainedDecodedCandidate,
        newly_decoded: bool,
    ) -> Option<RetainedDecodedCandidate> {
        let candidate_pts = candidate.extent.start_pts;
        let after = candidate_pts > self.target_pts;
        let slot = if after {
            &mut self.after
        } else {
            &mut self.before
        };
        let current_pts = slot.as_ref().map(|current| current.extent.start_pts);
        if Self::should_replace(after, candidate_pts, current_pts) {
            // Ready frames can arrive out of PTS order. If this decoded
            // frame replaces the lookahead, the old one bounds it. Cached
            // seeds alone do not establish adjacency.
            if newly_decoded
                && after
                && let Some(successor) = current_pts
            {
                candidate.extent = candidate.extent.with_successor(successor);
            }
            return slot.replace(candidate);
        }
        if newly_decoded && current_pts == Some(candidate_pts) {
            self.duplicate_pts.get_or_insert(candidate_pts);
        }
        None
    }

    pub(super) fn before(&self) -> Option<&RetainedDecodedCandidate> {
        self.before.as_ref()
    }

    pub(super) fn after(&self) -> Option<&RetainedDecodedCandidate> {
        self.after.as_ref()
    }

    pub(super) fn duplicate_pts(&self) -> Option<i64> {
        self.duplicate_pts
    }

    pub(super) fn validate_exact_ordering(
        &self,
        path: &Path,
        access_mode: PreviewDecodeAccessMode,
    ) -> Result<()> {
        if access_mode == PreviewDecodeAccessMode::ScrubCursor {
            return Ok(());
        }
        let Some(duplicate_pts) = self.duplicate_pts() else {
            return Ok(());
        };
        Err(MondrianError::DecodeTemporalMismatch {
            asset_id: path.display().to_string(),
            access_mode: access_mode.as_str().to_owned(),
            requested_pts: Some(self.target_pts),
            selected_pts: Some(duplicate_pts),
            selected_duration_pts: None,
        })
    }

    pub(super) fn take_successor(
        &mut self,
        selected_extent: DecodedTemporalExtent,
    ) -> Option<RetainedDecodedCandidate> {
        self.after
            .take()
            .filter(|candidate| candidate.extent.start_pts > selected_extent.start_pts)
    }
}
