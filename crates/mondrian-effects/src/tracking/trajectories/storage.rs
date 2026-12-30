//! Shared point analysis wire format. The decoder owns input interpretation;
//! this layer needs the evidence of that decision and the original sample
//! schedule, without importing a media decoder or a renderer.

use super::{invalid, PointSeeds, PointTracks, TrackRequest, TrackingError, MAX_TRACK_FRAMES};
use crate::tracking::{AnalysisSource, PointMatchMode, PointTrackingSettings};
use crate::{EffectNode, EffectType};
use mondrian_core::{PropertyValue, SourceSampleTarget, TimelineTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::mem::{size_of, size_of_val};

const RECORD_KEY: &str = "point_tracking_analysis";
const REVISION: u32 = 2;
/// Decoder and replay use one maximum analysis raster dimension.
pub const MAX_TRACK_RASTER_DIMENSION: u32 = 2048;

// Stable parameter identities survive placement, copy and property namespacing.
// Analysis does not evaluate animation at an arbitrary playhead.
fn control<'a>(effect: &'a EffectNode, name: &str) -> Result<&'a PropertyValue, TrackingError> {
    if effect.effect_type != EffectType::PointTracker {
        return Err(invalid("expected a point tracker effect"));
    }
    let id = effect.effect_type.parameter_id(name).map_err(|e| invalid(&e.to_string()))?;
    let mut matches = effect
        .properties
        .iter()
        .filter(|(_, property)| property.descriptor.parameter_id() == &id);
    let (_, property) = matches.next().ok_or_else(|| invalid(&format!("missing {name}")))?;
    if matches.next().is_some() || property.is_enabled() || property.is_animated() {
        return Err(invalid(&format!("expected one static {name} control")));
    }
    property.validate().map_err(|e| invalid(&e.to_string()))?;
    Ok(property.static_value())
}

fn integer<T: TryFrom<i64>>(effect: &EffectNode, name: &str) -> Result<T, TrackingError> {
    if let PropertyValue::Int(value) = control(effect, name)?
        && let Ok(value) = T::try_from(*value)
    {
        return Ok(value);
    }
    Err(invalid(&format!("invalid point tracker {name}")))
}

impl TrackRequest {
    /// Controls that invalidate measurements. Display and smoothing are
    /// evaluated independently and never cause an analysis cache miss.
    pub fn from_effect(effect: &EffectNode) -> Result<Self, TrackingError> {
        let PropertyValue::Enum(key) = control(effect, "match_mode")? else {
            return Err(invalid("expected a point match mode"));
        };
        let mode = match key.as_str() {
            "full_pixel" => PointMatchMode::FullPixel,
            "luminance" => PointMatchMode::Luminance,
            "chroma" => PointMatchMode::Chroma,
            _ => return Err(invalid("unknown point match mode")),
        };
        let request = Self {
            reference: integer(effect, "reference_frame")?,
            seeds: PointSeeds::Automatic(integer(effect, "count")?),
            matching: PointTrackingSettings {
                search_radius: integer(effect, "search_radius")?,
                mode,
            },
        };
        // Capture later validates the reference against the actual interval.
        request.validate(MAX_TRACK_FRAMES)?;
        Ok(request)
    }

    /// One discrete radius shared by preview overlays and baked transforms.
    pub fn smoothing_radius(effect: &EffectNode) -> Result<u8, TrackingError> {
        match control(effect, "smoothing")? {
            PropertyValue::Float(value) if (0.0..=100.0).contains(value) => Ok(value.round() as u8),
            _ => Err(invalid("invalid point smoothing radius")),
        }
    }

    /// The display switch does not alter stored observations.
    pub fn show_tracks(effect: &EffectNode) -> Result<bool, TrackingError> {
        match control(effect, "show_tracks")? {
            PropertyValue::Bool(show) => Ok(*show),
            _ => Err(invalid("invalid point track visibility")),
        }
    }
}

/// Complete measurements and replay evidence. A host can check schedules
/// without a decoder. Authorizing a new transfer also requires current media
/// evidence and the full host-side input identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "AnalysisWire")]
pub struct PointTrackAnalysis(AnalysisWire);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisWire {
    revision: u32,
    source: AnalysisSource,
    input_identity: [u8; 32],
    end: TimelineTime,
    targets: Box<[SourceSampleTarget]>,
    tracks: PointTracks,
}

impl TryFrom<AnalysisWire> for PointTrackAnalysis {
    type Error = TrackingError;
    fn try_from(record: AnalysisWire) -> Result<Self, Self::Error> {
        if record.revision != REVISION {
            return Err(invalid("unsupported point tracking analysis revision"));
        }
        let samples = record.tracks.samples();
        if !record.source.media.authorizes_reuse()
            || samples.len() != record.targets.len()
            || samples.last().is_none_or(|last| last.time >= record.end)
            || record.tracks.raster().iter().any(|&n| n > MAX_TRACK_RASTER_DIMENSION)
        {
            return Err(invalid("inconsistent point tracking evidence"));
        }
        Ok(Self(record))
    }
}

impl PointTrackAnalysis {
    /// Seal one analyzed sample set using the same checks as project reload.
    pub fn new(
        source: AnalysisSource,
        input_identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: PointTracks,
    ) -> Result<Self, TrackingError> {
        Self::try_from(AnalysisWire {
            revision: REVISION,
            source,
            input_identity,
            end,
            targets,
            tracks,
        })
    }

    /// Original asset, stream and file revision.
    pub const fn source(&self) -> AnalysisSource {
        self.0.source
    }
    /// Opaque, versioned identity supplied by the host at measurement.
    pub const fn input_identity(&self) -> [u8; 32] {
        self.0.input_identity
    }
    /// Exclusive end of the original Clip-local interval.
    pub const fn end(&self) -> TimelineTime {
        self.0.end
    }
    /// Interpreted source targets in exact observation order.
    pub fn targets(&self) -> &[SourceSampleTarget] {
        &self.0.targets
    }
    /// Ordered measurements with reference-relative point identities.
    pub const fn tracks(&self) -> &PointTracks {
        &self.0.tracks
    }

    /// Include the owned arrays and row payloads exactly once.
    pub fn retained_bytes_estimate(&self) -> usize {
        let tracks = self.tracks();
        let seed_bytes = match &tracks.request().seeds {
            PointSeeds::Positions(positions) => size_of_val(&**positions),
            PointSeeds::Automatic(_) => 0,
        };
        let base = size_of::<Self>()
            .saturating_add(seed_bytes)
            .saturating_add(size_of_val(self.targets()))
            .saturating_add(size_of_val(tracks.samples()));
        tracks.samples().iter().fold(base, |total, row| {
            total.saturating_add(size_of_val(&*row.observations))
        })
    }

    /// Cheap Inspector hint only. Never use this in place of full validation.
    pub fn has_current_record(effect: &EffectNode) -> bool {
        let Some(record) = effect.params.get(RECORD_KEY) else {
            return false;
        };
        if record.get("revision").and_then(Value::as_u64) != Some(u64::from(REVISION)) {
            return false;
        }
        let Some(value) = record.get("tracks").and_then(|v| v.get("request")) else {
            return false;
        };
        // The effect supports automatic seeds only. Don't materialize arrays
        // from an untrusted project on an Inspector paint.
        if value.get("seeds").and_then(|v| v.get("Automatic")).is_none() {
            return false;
        }
        matches!(
            (TrackRequest::from_effect(effect), TrackRequest::deserialize(value)),
            (Ok(current), Ok(saved)) if current == saved
        )
    }

    /// Replace only this record and only after the complete payload is valid.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), TrackingError> {
        if self.tracks().request() != &TrackRequest::from_effect(effect)? {
            return Err(invalid(
                "point analysis controls changed before publication",
            ));
        }
        let value = serde_json::to_value(self).map_err(|e| invalid(&e.to_string()))?;
        if effect.params.is_null() {
            effect.params = Value::Object(Default::default());
        }
        effect
            .params
            .as_object_mut()
            .ok_or_else(|| invalid("invalid point tracker metadata"))?
            .insert(RECORD_KEY.to_owned(), value);
        Ok(())
    }
}

/// Missing or superseded measurements have no visual result. Malformed
/// records must fail, including when other controls have since changed.
pub fn effect_tracks(effect: &EffectNode) -> Result<Option<PointTrackAnalysis>, TrackingError> {
    if effect.effect_type != EffectType::PointTracker {
        return Err(invalid("expected a point tracker effect"));
    }
    if !effect.params.is_object() && !effect.params.is_null() {
        return Err(invalid("invalid point tracker metadata"));
    }
    let Some(value) = effect.params.get(RECORD_KEY) else {
        return Ok(None);
    };
    let analysis = PointTrackAnalysis::deserialize(value).map_err(|e| invalid(&e.to_string()))?;
    let current = TrackRequest::from_effect(effect)?;
    Ok((analysis.tracks().request() == &current).then_some(analysis))
}

#[cfg(test)]
mod tests;
