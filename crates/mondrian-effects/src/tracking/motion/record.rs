use super::{invalid, picture::Picture, MotionAnalysis, MotionPayload, PointTracks};
use crate::tracking::{
    bounds::{self, MAX_TRACK_FRAMES},
    AnalysisSource, TrackingError,
};
use crate::EffectNode;
use mondrian_core::{ResolvedPictureGeometry, SourceSampleTarget, TimelineTime};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Complete measurements paired with the evidence needed for repeatable
/// playback. Point and surface records share the same transparent envelope.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct AnalysisRecord<T>(Wire<T>);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire<T> {
    revision: u32,
    source: AnalysisSource,
    input_identity: [u8; 32],
    end: TimelineTime,
    #[serde(deserialize_with = "bounds::frames")]
    targets: Box<[SourceSampleTarget]>,
    tracks: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture: Option<Picture>,
}

impl<'de, T: MotionPayload> Deserialize<'de> for AnalysisRecord<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::checked(Wire::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl<T: MotionPayload> AnalysisRecord<T> {
    fn checked(record: Wire<T>) -> Result<Self, TrackingError> {
        if record.revision != T::REVISION {
            return Err(invalid("unsupported clip analysis revision"));
        }
        let n = record.tracks.frame_count();
        if T::REQUIRES_PICTURE != record.picture.is_some()
            || !record.source.media.authorizes_reuse()
            || !(1..=MAX_TRACK_FRAMES).contains(&n)
            || n != record.targets.len()
            || record.tracks.time_at(n - 1).is_none_or(|last| last >= record.end)
            || !bounds::valid_raster(record.tracks.raster())
        {
            return Err(invalid("inconsistent clip analysis evidence"));
        }
        record.tracks.validate_picture(record.picture.map(|p| p.0))?;
        Ok(Self(record))
    }

    /// Seal completed observations under the same validation as project load.
    fn seal(
        source: AnalysisSource,
        input_identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: T,
        picture: Option<ResolvedPictureGeometry>,
    ) -> Result<Self, TrackingError> {
        let picture = picture.map(Picture);
        if let Some(picture) = picture {
            picture.validate()?;
        }
        Self::checked(Wire {
            revision: T::REVISION,
            source,
            input_identity,
            end,
            targets,
            tracks,
            picture,
        })
    }

    /// Asset, video stream and file version used at measurement.
    pub const fn source(&self) -> AnalysisSource {
        self.0.source
    }
    /// Opaque host identity of the concrete decode and color decisions.
    pub const fn input_identity(&self) -> [u8; 32] {
        self.0.input_identity
    }
    /// Exclusive end of the clip-local sample interval.
    pub const fn end(&self) -> TimelineTime {
        self.0.end
    }
    /// Original interpreted source sample targets in observation order.
    pub fn targets(&self) -> &[SourceSampleTarget] {
        &self.0.targets
    }
    /// Checked algorithm-specific evidence.
    pub const fn tracks(&self) -> &T {
        &self.0.tracks
    }
    /// Count inline data and each retained allocation once.
    pub fn retained_bytes_estimate(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(std::mem::size_of_val(self.targets()))
            .saturating_add(self.tracks().heap_bytes())
    }

    /// Inspector hint only. Read controls without allocating an observation
    /// history on each paint. Never use this to authorize rendering or baking.
    pub fn has_current_record(effect: &EffectNode) -> bool {
        let Some(record) = effect.params.get(T::KEY) else {
            return false;
        };
        if record.get("revision").and_then(Value::as_u64) != Some(u64::from(T::REVISION)) {
            return false;
        }
        if let Some(tracks) = record.get("tracks")
            && let Ok(request) = T::request_for(effect)
        {
            return T::request_hint(tracks, &request);
        }
        false
    }

    /// Decode and validate before deciding whether observations are current.
    /// Corrupt observations cannot masquerade as a superseded request.
    pub fn from_effect(effect: &EffectNode) -> Result<Option<Self>, TrackingError> {
        if !effect.params.is_object() && !effect.params.is_null() {
            return Err(invalid("invalid clip analysis metadata"));
        }
        let current = T::request_for(effect)?;
        let Some(value) = effect.params.get(T::KEY) else {
            return Ok(None);
        };
        let record = Self::deserialize(value).map_err(|e| invalid(&e.to_string()))?;
        Ok(record.tracks().matches_request(&current)?.then_some(record))
    }

    /// Replace one metadata entry only when the effect still matches.
    pub fn store_in_effect(&self, effect: &mut EffectNode) -> Result<(), TrackingError> {
        if !self.tracks().matches_request(&T::request_for(effect)?)? {
            return Err(invalid("analysis controls changed before publication"));
        }
        let value = serde_json::to_value(self).map_err(|e| invalid(&e.to_string()))?;
        if effect.params.is_null() {
            effect.params = Value::Object(Default::default());
        }
        effect
            .params
            .as_object_mut()
            .ok_or_else(|| invalid("invalid clip analysis metadata"))?
            .insert(T::KEY.to_owned(), value);
        Ok(())
    }
}

impl AnalysisRecord<PointTracks> {
    /// Seal a legacy point measurement without adding geometry to its wire.
    pub fn new(
        source: AnalysisSource,
        input_identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: PointTracks,
    ) -> Result<Self, TrackingError> {
        Self::seal(source, input_identity, end, targets, tracks, None)
    }
}

impl AnalysisRecord<MotionAnalysis> {
    /// Seal the measured paths and the full-resolution source interpretation.
    pub fn new(
        source: AnalysisSource,
        input_identity: [u8; 32],
        end: TimelineTime,
        targets: Box<[SourceSampleTarget]>,
        tracks: MotionAnalysis,
        picture: ResolvedPictureGeometry,
    ) -> Result<Self, TrackingError> {
        Self::seal(source, input_identity, end, targets, tracks, Some(picture))
    }

    /// Full encoded source geometry, independent of the smaller analysis grid.
    pub fn picture(&self) -> ResolvedPictureGeometry {
        self.0.picture.expect("validated motion geometry").0
    }
}
