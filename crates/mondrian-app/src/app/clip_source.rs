//! Resolve physical source facts at the product/Timeline boundary.
use super::{AppState, AssetKind};
use mondrian_assets::AssetRecord;
use mondrian_core::{AudioSourceComponentId, MondrianError, TimelineTime};
use mondrian_timeline::{audio::AudioComponentSource, Clip, CutSourceExtent};

impl AppState {
    pub(super) fn cut_source_extent(
        &self,
        clip: &Clip,
        is_video: bool,
    ) -> mondrian_core::Result<CutSourceExtent> {
        if let Some(sequence_id) = clip.nested_sequence_id() {
            let sequence = self.sequence_by_id(sequence_id).ok_or_else(|| {
                MondrianError::WorkflowStepFailed {
                    step_id: "cut_source_extent".to_owned(),
                    reason: format!("nested Sequence {sequence_id} is unavailable"),
                }
            })?;
            return Ok(CutSourceExtent::Finite(sequence.total_duration()?));
        }
        let Some(asset_id) = clip.media_asset_id() else {
            return Ok(CutSourceExtent::Timeless);
        };
        let Some(library) = self.asset_library() else {
            return Ok(CutSourceExtent::ExistingWindow);
        };
        let Some(asset) = library.get_asset(asset_id)? else {
            return Ok(CutSourceExtent::ExistingWindow);
        };
        if asset.kind == AssetKind::StillImage {
            return Ok(CutSourceExtent::Timeless);
        }
        let Some(probe) = asset.media_probe() else {
            return Ok(CutSourceExtent::ExistingWindow);
        };
        if !is_video && !clip.audio_components.is_empty() {
            // Each logical audio component resolves through the admitted
            // source revision. The shortest selected stream constrains the
            // Clip, including currently disabled authored components.
            let mut duration: Option<TimelineTime> = None;
            for component in &clip.audio_components {
                let AudioComponentSource::Media { component_id } = component.source else {
                    return Ok(CutSourceExtent::ExistingWindow);
                };
                let Some(measured) = asset_audio_component_duration(&asset, component_id)? else {
                    return Ok(CutSourceExtent::ExistingWindow);
                };
                duration = Some(duration.map_or(measured, |current| current.min(measured)));
            }
            return Ok(duration.map_or(CutSourceExtent::ExistingWindow, CutSourceExtent::Finite));
        }
        Ok(source_duration_from_probe(probe, is_video)?
            .map_or(CutSourceExtent::ExistingWindow, CutSourceExtent::Finite))
    }
}

/// Source duration from the selected primary stream, with the existing
/// container-duration fallback when the stream duration was unavailable.
pub(super) fn source_duration_from_probe(
    probe: &mondrian_core::MediaInfo,
    is_video: bool,
) -> mondrian_core::Result<Option<TimelineTime>> {
    if is_video
        && let Some(exact) = probe.primary_video().and_then(|stream| stream.exact_duration)
        && exact > TimelineTime::ZERO
    {
        return Ok(Some(exact));
    }
    let stream_duration = if is_video {
        let Some(stream) = probe.primary_video() else {
            return Ok(None);
        };
        stream.duration
    } else {
        let Some(stream) = probe.primary_audio() else {
            return Ok(None);
        };
        stream.duration
    };
    let duration = stream_duration
        .filter(|duration| !duration.is_zero())
        .or((!probe.duration.is_zero()).then_some(probe.duration));
    Ok(duration.map(TimelineTime::from_duration).transpose()?)
}

/// Duration of the logical audio component actually bound to this asset.
/// A container fallback remains available when a coherent stream omitted its
/// duration, as it is for the primary picture stream.
pub(super) fn asset_audio_component_duration(
    asset: &AssetRecord,
    component_id: AudioSourceComponentId,
) -> mondrian_core::Result<Option<TimelineTime>> {
    let Some(probe) = asset.media_probe() else {
        return Ok(None);
    };
    let Some(selection) = asset.admitted_audio_source_selection(component_id) else {
        return Ok(None);
    };
    let Some(stream) = probe
        .audio_streams
        .iter()
        .find(|stream| stream.index == selection.stream_index())
    else {
        return Ok(None);
    };
    let duration = stream
        .duration
        .filter(|duration| !duration.is_zero())
        .or((!probe.duration.is_zero()).then_some(probe.duration));
    Ok(duration.map(TimelineTime::from_duration).transpose()?)
}

pub(super) fn asset_picture_duration(
    asset: &AssetRecord,
) -> mondrian_core::Result<Option<TimelineTime>> {
    let Some(probe) = asset.media_probe() else {
        return Ok(None);
    };
    source_duration_from_probe(probe, true)
}
