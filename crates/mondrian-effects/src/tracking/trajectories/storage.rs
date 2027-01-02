//! Shared point analysis wire format. The decoder owns input interpretation;
//! this layer needs the evidence of that decision and the original sample
//! schedule, without importing a media decoder or a renderer.

use super::{invalid, PointSeeds, PointTracks, TrackRequest, TrackingError, MAX_TRACK_FRAMES};
use crate::tracking::{
    motion::{AnalysisRecord, Controls, MotionPayload},
    PointMatchMode, PointTrackingFrame, PointTrackingSettings,
};
use crate::{EffectNode, EffectType};
use mondrian_core::TimelineTime;
use serde::Deserialize;
use serde_json::Value;
use std::mem::size_of_val;

#[cfg(test)]
use {
    crate::tracking::AnalysisSource,
    mondrian_core::{PropertyValue, SourceSampleTarget},
    std::mem::size_of,
};

const RECORD_KEY: &str = "point_tracking_analysis";

/// Persisted point trajectories and source evidence (revision 2).
pub type PointTrackAnalysis = AnalysisRecord<PointTracks>;

fn controls(effect: &EffectNode) -> Result<Controls<'_>, TrackingError> {
    if effect.effect_type != EffectType::PointTracker {
        return Err(invalid("expected a point tracker effect"));
    }
    Ok(Controls(effect))
}

impl TrackRequest {
    /// Measurement controls only. Visibility and smoothing affect replay.
    pub fn from_effect(effect: &EffectNode) -> Result<Self, TrackingError> {
        let controls = controls(effect)?;
        let mode = match controls.key("match_mode")? {
            "full_pixel" => PointMatchMode::FullPixel,
            "luminance" => PointMatchMode::Luminance,
            "chroma" => PointMatchMode::Chroma,
            _ => return Err(invalid("unknown point match mode")),
        };
        let request = Self {
            reference: controls.integer("reference_frame")?,
            seeds: PointSeeds::Automatic(controls.integer("count")?),
            matching: PointTrackingSettings {
                search_radius: controls.integer("search_radius")?,
                mode,
            },
        };
        request.validate(MAX_TRACK_FRAMES)?;
        Ok(request)
    }

    /// One discrete radius shared by overlays and baked transforms.
    pub fn smoothing_radius(effect: &EffectNode) -> Result<u8, TrackingError> {
        let value = controls(effect)?.float("smoothing")?;
        if !(0.0..=100.0).contains(&value) {
            return Err(invalid("invalid point smoothing radius"));
        }
        Ok(value.round() as u8)
    }
    /// Display without modifying observations.
    pub fn show_tracks(effect: &EffectNode) -> Result<bool, TrackingError> {
        controls(effect)?.flag("show_tracks")
    }
}

/// Read the current point analysis without accepting malformed metadata.
pub fn effect_tracks(effect: &EffectNode) -> Result<Option<PointTrackAnalysis>, TrackingError> {
    PointTrackAnalysis::from_effect(effect)
}

impl MotionPayload for PointTracks {
    type Request = TrackRequest;
    const KEY: &'static str = RECORD_KEY;
    const REVISION: u32 = 2;
    const REQUIRES_PICTURE: bool = false;

    fn request_for(effect: &EffectNode) -> Result<TrackRequest, TrackingError> {
        TrackRequest::from_effect(effect)
    }
    fn validate_request(request: &TrackRequest, length: usize) -> Result<(), TrackingError> {
        request.validate(length)
    }
    fn measure<E: From<TrackingError>>(
        request: TrackRequest,
        times: &[TimelineTime],
        load: impl FnMut(usize) -> Result<PointTrackingFrame, E>,
        canceled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, E> {
        Self::analyze(request, times, load, canceled, progress)
    }
    fn matches_request(&self, request: &TrackRequest) -> Result<bool, TrackingError> {
        Ok(self.request() == request)
    }
    fn request_hint(value: &Value, request: &TrackRequest) -> bool {
        let Some(saved) = value.get("request") else {
            return false;
        };
        // Avoid materializing a point list from untrusted project metadata.
        saved.get("seeds").and_then(|v| v.get("Automatic")).is_some()
            && TrackRequest::deserialize(saved).as_ref().is_ok_and(|r| r == request)
    }
    fn frame_count(&self) -> usize {
        self.samples().len()
    }
    fn time_at(&self, index: usize) -> Option<TimelineTime> {
        self.samples().get(index).map(|s| s.time)
    }
    fn raster(&self) -> [u32; 2] {
        self.raster()
    }
    fn heap_bytes(&self) -> usize {
        let seed_bytes = match &self.request().seeds {
            PointSeeds::Positions(positions) => size_of_val(&**positions),
            PointSeeds::Automatic(_) => 0,
        };
        let bytes = seed_bytes.saturating_add(size_of_val(self.samples()));
        self.samples().iter().fold(bytes, |total, row| {
            total.saturating_add(size_of_val(&*row.observations))
        })
    }
}

#[cfg(test)]
mod tests;
