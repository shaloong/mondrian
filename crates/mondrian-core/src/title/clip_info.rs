use super::{required_enum, required_text, title_error};
use crate::automation::{
    ParameterInvalidValuePolicy, ParameterNumericContract, ParameterTextMode, ParameterUnit,
    PropertyBag, PropertyDescriptor, PropertyValue,
};
use crate::{
    AssetId, AudioSourceComponentId, AudioSourceTimecode, BasicTitle, ParameterId, Result,
    TimelineTime, TrackId,
};
use std::{collections::HashMap, path::Path};

impl BasicTitle {
    pub const CLIP_INFO_POSITION_PATH: &'static str = "title.clip_info.position";
    pub const CLIP_INFO_FIELD_PATH: &'static str = "title.clip_info.field";
    pub const CLIP_INFO_TRACK_PATH: &'static str = "title.clip_info.track";

    pub const CLIP_INFO_PROPERTY_PATHS: [&'static str; 3] = [
        Self::CLIP_INFO_FIELD_PATH,
        Self::CLIP_INFO_TRACK_PATH,
        Self::CLIP_INFO_POSITION_PATH,
    ];
}

/// Metadata supplied by an editorial Clip at the requested Sequence time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleClipInfoField {
    ClipName,
    ReelName,
    AssetName,
    FileName,
    MediaFrameRate,
    VideoCodec,
    EncodedResolution,
    Scene,
    Shot,
    Take,
    Camera,
    Keywords,
    ExternalSourceId,
}

impl TitleClipInfoField {
    const CHOICES: &'static [(&'static str, &'static str, Self)] = &[
        ("clip_name", "Clip name", Self::ClipName),
        ("reel_name", "Reel name", Self::ReelName),
        ("asset_name", "Asset Library name", Self::AssetName),
        ("file_name", "File name", Self::FileName),
        ("media_frame_rate", "Media frame rate", Self::MediaFrameRate),
        ("video_codec", "Video codec", Self::VideoCodec),
        (
            "encoded_resolution",
            "Encoded resolution",
            Self::EncodedResolution,
        ),
        ("scene", "Scene", Self::Scene),
        ("shot", "Shot", Self::Shot),
        ("take", "Take", Self::Take),
        ("camera", "Camera", Self::Camera),
        ("keywords", "Keywords", Self::Keywords),
        (
            "external_source_id",
            "External source ID",
            Self::ExternalSourceId,
        ),
    ];

    pub(super) fn from_key(key: &str) -> Option<Self> {
        Self::CHOICES.iter().find(|entry| entry.0 == key).map(|entry| entry.2)
    }

    pub(super) fn choices() -> Vec<super::ParameterEnumOption> {
        Self::CHOICES
            .iter()
            .map(|&(key, caption, _)| {
                super::ParameterEnumOption::new(
                    key,
                    caption,
                    format!("mondrian.title.option.{key}"),
                )
            })
            .collect()
    }

    /// Whether the field requires source asset metadata at evaluation time.
    pub const fn uses_asset_metadata(self) -> bool {
        matches!(self, Self::AssetName | Self::FileName) || self.uses_video_stream()
    }

    /// Stream fields share one frozen probe snapshot, independently of rate evidence.
    pub const fn uses_video_stream(self) -> bool {
        matches!(
            self,
            Self::MediaFrameRate
                | Self::VideoCodec
                | Self::EncodedResolution
                | Self::ReelName
                | Self::Scene
                | Self::Shot
                | Self::Take
                | Self::Camera
                | Self::Keywords
        )
    }
}

/// Title labels and recording clocks observed for a file-backed Asset by a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleAssetNames {
    pub asset_name: Option<String>,
    pub file_name: Option<String>,
    pub media_frame_rate: Option<String>,
    pub video_codec: Option<String>,
    pub encoded_resolution: Option<String>,
    pub production: crate::VideoProductionMetadata,
    pub sound_timecodes: HashMap<AudioSourceComponentId, AudioSourceTimecode>,
}

impl TitleAssetNames {
    /// Resolve the asset and file display names from the source description.
    pub fn from_source(asset_name: Option<&str>, path: &Path) -> Self {
        Self {
            asset_name: asset_name.map(str::to_owned),
            file_name: path.file_name().and_then(|name| name.to_str()).map(str::to_owned),
            media_frame_rate: None,
            video_codec: None,
            encoded_resolution: None,
            production: Default::default(),
            sound_timecodes: HashMap::new(),
        }
    }

    /// Freeze the admitted original video stream. The encoded raster precedes
    /// display orientation, pixel aspect correction and proxy sampling.
    pub fn set_video_stream(&mut self, video: &crate::VideoStreamInfo) {
        self.production.clone_from(&video.production);
        self.set_media_frame_rate(video);
        self.video_codec = codec_label(&video.codec).map(str::to_owned);
        self.encoded_resolution = (video.width > 0 && video.height > 0)
            .then(|| format!("{} x {}", video.width, video.height));
    }

    /// Use a reduced, proven positive video rate. Clear the field if the rate is unknown.
    pub fn set_media_frame_rate(&mut self, video: &crate::VideoStreamInfo) {
        let rate = video.frame_rate;
        self.media_frame_rate = (video.frame_rate_proven && rate.num > 0 && rate.den > 0)
            .then(|| format!("{} fps", rate.reduce()));
    }
}

fn codec_label(codec: &crate::VideoCodec) -> Option<&str> {
    use crate::{ProResVariant, VideoCodec};
    Some(match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::H265 => "H.265",
        VideoCodec::Av1 => "AV1",
        VideoCodec::Vp9 => "VP9",
        VideoCodec::ProRes(variant) => match variant {
            ProResVariant::Proxy => "ProRes Proxy",
            ProResVariant::Lt => "ProRes LT",
            ProResVariant::Standard => "ProRes 422",
            ProResVariant::Hq => "ProRes 422 HQ",
            ProResVariant::R4444 => "ProRes 4444",
            ProResVariant::R4444Xq => "ProRes 4444 XQ",
        },
        VideoCodec::DnxHd => "DNxHD",
        VideoCodec::DnxHr => "DNxHR",
        VideoCodec::Cineform => "CineForm",
        VideoCodec::Raw => "RAW",
        VideoCodec::OpenExr => "OpenEXR",
        VideoCodec::Other(name) => {
            // Extension probes may give a bounded technical identifier.
            // Never turn an unknown sentinel or a malformed label into text.
            if name.len() > 64 || !name.bytes().all(|byte| byte.is_ascii_graphic() || byte == b' ')
            {
                return None;
            }
            let name = name.trim();
            if name.is_empty()
                || ["none", "unknown", "unspecified"]
                    .iter()
                    .any(|item| name.eq_ignore_ascii_case(item))
            {
                return None;
            }
            name
        }
    })
}

/// Labels frozen from a host's Asset Library or an admitted export snapshot.
pub type TitleAssetMetadata = HashMap<AssetId, TitleAssetNames>;

/// Resolved author controls for a Clip Info title.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleClipInfo {
    pub field: TitleClipInfoField,
    /// Absent selects the topmost eligible video track.
    pub track_id: Option<TrackId>,
    /// Normalized anchor in the owner Sequence's author raster.
    pub position: [f32; 2],
}

impl TitleClipInfo {
    pub(super) fn read_from(properties: &PropertyBag) -> Result<Self> {
        let field = TitleClipInfoField::from_key(&required_enum(
            properties,
            BasicTitle::CLIP_INFO_FIELD_PATH,
            TimelineTime::ZERO,
        )?)
        .ok_or_else(|| title_error("unknown Clip Info field"))?;
        let track_id = read_metadata_track(properties, BasicTitle::CLIP_INFO_TRACK_PATH)?;
        let Some(PropertyValue::Vec2(position)) =
            properties.evaluate(BasicTitle::CLIP_INFO_POSITION_PATH, TimelineTime::ZERO)
        else {
            return Err(title_error("Clip Info position must have two components"));
        };
        Ok(Self { field, track_id, position: position.to_array() })
    }
}

pub(super) fn read_metadata_track(properties: &PropertyBag, path: &str) -> Result<Option<TrackId>> {
    let track = required_text(properties, path, TimelineTime::ZERO)?;
    if track.is_empty() {
        return Ok(None);
    }
    let id = track
        .parse::<uuid::Uuid>()
        .map_err(|_| title_error("Metadata source track must be a video Track ID"))?;
    if id.is_nil() || id.to_string() != track {
        return Err(title_error(
            "Metadata source track must use a canonical Track ID",
        ));
    }
    Ok(Some(TrackId(id)))
}

pub(super) fn descriptors() -> [PropertyDescriptor; 3] {
    let field = |path, id, label, value| {
        PropertyDescriptor::new(path, label, value)
            .with_parameter_id(ParameterId::new_static(id))
            .with_animatable(false)
    };
    [
        field(
            BasicTitle::CLIP_INFO_FIELD_PATH,
            "mondrian.title.clip_info.field",
            "显示",
            PropertyValue::Enum("clip_name".to_owned()),
        )
        .with_enum_options(TitleClipInfoField::choices()),
        field(
            BasicTitle::CLIP_INFO_TRACK_PATH,
            "mondrian.title.clip_info.track",
            "源轨道",
            PropertyValue::Text(String::new()),
        )
        .with_text_mode(ParameterTextMode::SingleLine),
        field(
            BasicTitle::CLIP_INFO_POSITION_PATH,
            "mondrian.title.clip_info.position",
            "位置",
            PropertyValue::Vec2([0.5, 0.88].into()),
        )
        .with_numeric_contract(
            ParameterUnit::Unitless,
            ParameterNumericContract::closed(
                0.0,
                1.0,
                Some(0.001),
                ParameterInvalidValuePolicy::Reject,
            )
            .expect("valid Clip Info normalized coordinate range"),
        ),
    ]
}
