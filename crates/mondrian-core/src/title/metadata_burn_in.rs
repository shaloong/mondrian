use super::{
    clip_info, enum_options, required_enum, required_float, required_int, timecode, title_error,
};
use crate::automation::{
    ParameterInvalidValuePolicy, ParameterNumericContract, ParameterTextMode, ParameterUnit,
    PropertyBag, PropertyDescriptor, PropertyValue,
};
use crate::{
    AudioSourceTimecode, DisplayTimecodeError, ParameterId, Rational, Result, SmpteCountingMode,
    SourceSampleTarget, TimelineTime, TitleClipInfoField, TitleTimecodeFormat, TrackId,
};

/// Stable author paths for an independently positioned metadata line.
#[derive(Debug, Clone, Copy)]
pub struct TitleMetadataLinePaths {
    pub enabled: &'static str,
    pub field: &'static str,
    pub position: &'static str,
    pub scale: &'static str,
    pub track: &'static str,
    pub format: &'static str,
    pub display_rate: &'static str,
    pub time_origin: &'static str,
    pub offset: &'static str,
    pub start_frame: &'static str,
}

impl TitleMetadataLinePaths {
    /// Whether a property path belongs to this metadata line.
    pub fn contains(self, path: &str) -> bool {
        [
            self.enabled,
            self.field,
            self.position,
            self.scale,
            self.track,
            self.format,
            self.display_rate,
            self.time_origin,
            self.offset,
            self.start_frame,
        ]
        .contains(&path)
    }
}

macro_rules! line_paths {
    ($n:literal) => {
        TitleMetadataLinePaths {
            enabled: concat!("title.metadata.line_", $n, ".enabled"),
            field: concat!("title.metadata.line_", $n, ".field"),
            position: concat!("title.metadata.line_", $n, ".position"),
            scale: concat!("title.metadata.line_", $n, ".scale"),
            track: concat!("title.metadata.line_", $n, ".track"),
            format: concat!("title.metadata.line_", $n, ".format"),
            display_rate: concat!("title.metadata.line_", $n, ".display_rate"),
            time_origin: concat!("title.metadata.line_", $n, ".time_origin"),
            offset: concat!("title.metadata.line_", $n, ".offset"),
            start_frame: concat!("title.metadata.line_", $n, ".start_frame"),
        }
    };
}

pub const TITLE_METADATA_LINE_PATHS: [TitleMetadataLinePaths; 5] = [
    line_paths!("1"),
    line_paths!("2"),
    line_paths!("3"),
    line_paths!("4"),
    line_paths!("5"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleMetadataField {
    Clip(TitleClipInfoField),
    SequenceTimecode,
    SourceTimecode,
    SoundTimecode,
}

/// One selected audio recording with its placement's exact source coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleSoundTimecodeSample {
    pub recording: AudioSourceTimecode,
    pub source: SourceSampleTarget,
}

impl TitleMetadataField {
    /// Whether this field uses the timecode formatting controls.
    pub const fn is_timecode(self) -> bool {
        matches!(
            self,
            Self::SequenceTimecode | Self::SourceTimecode | Self::SoundTimecode
        )
    }

    /// Whether evaluation needs metadata from the underlying picture or sound asset.
    pub const fn uses_asset_metadata(self) -> bool {
        matches!(self, Self::Clip(field) if field.uses_asset_metadata())
            || matches!(self, Self::SoundTimecode)
    }
}

/// Evaluated author state of one line, before the renderer resolves its source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleMetadataLine {
    pub enabled: bool,
    pub field: TitleMetadataField,
    pub position: [f32; 2],
    pub scale_percent: f32,
    pub track_id: Option<TrackId>,
    pub format: TitleTimecodeFormat,
    /// Absent preserves the clock of this line's own source.
    pub display_grid: Option<(Rational, SmpteCountingMode)>,
    pub offset_frames: i64,
    pub custom_start_frame: Option<i64>,
}

const FIXED_GRIDS: &[(&str, &str, Rational, SmpteCountingMode)] = &[
    (
        "fps_23976",
        "23.976",
        Rational::FPS_23976,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_24",
        "24",
        Rational::FPS_24,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_25",
        "25",
        Rational::FPS_25,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_2997",
        "29.97",
        Rational::FPS_2997,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_2997_df",
        "29.97 DF",
        Rational::FPS_2997,
        SmpteCountingMode::DropFrame,
    ),
    (
        "fps_30",
        "30",
        Rational::FPS_30,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_50",
        "50",
        Rational::FPS_50,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_5994",
        "59.94",
        Rational::FPS_5994,
        SmpteCountingMode::NonDropFrame,
    ),
    (
        "fps_5994_df",
        "59.94 DF",
        Rational::FPS_5994,
        SmpteCountingMode::DropFrame,
    ),
    (
        "fps_60",
        "60",
        Rational::FPS_60,
        SmpteCountingMode::NonDropFrame,
    ),
];

fn display_rates() -> Vec<super::ParameterEnumOption> {
    let mut choices = enum_options(&[("source_grid", "Follow source")]);
    choices.extend(FIXED_GRIDS.iter().map(|&(key, caption, _, _)| {
        super::ParameterEnumOption::new(key, caption, format!("mondrian.title.option.{key}"))
    }));
    choices
}

impl TitleMetadataLine {
    pub(super) fn read_from(
        properties: &PropertyBag,
        paths: TitleMetadataLinePaths,
    ) -> Result<Self> {
        let time = TimelineTime::ZERO;
        let field = match required_enum(properties, paths.field, time)?.as_str() {
            "sequence_timecode" => TitleMetadataField::SequenceTimecode,
            "source_timecode" => TitleMetadataField::SourceTimecode,
            "sound_timecode" => TitleMetadataField::SoundTimecode,
            key => TitleMetadataField::Clip(
                TitleClipInfoField::from_key(key)
                    .ok_or_else(|| title_error("unknown Metadata Burn-in field"))?,
            ),
        };
        let Some(PropertyValue::Vec2(position)) = properties.evaluate(paths.position, time) else {
            return Err(title_error(
                "Metadata Burn-in position must have two components",
            ));
        };
        let format = match required_enum(properties, paths.format, time)?.as_str() {
            "smpte" => TitleTimecodeFormat::Smpte,
            "frames" => TitleTimecodeFormat::Frames,
            "feet_35mm" => TitleTimecodeFormat::FeetAndFrames35mm,
            "feet_16mm" => TitleTimecodeFormat::FeetAndFrames16mm,
            _ => return Err(title_error("unknown Metadata Burn-in timecode format")),
        };
        let selected = required_enum(properties, paths.display_rate, time)?;
        let display_grid = if selected == "source_grid" {
            None
        } else {
            let &(_, _, rate, mode) = FIXED_GRIDS
                .iter()
                .find(|entry| entry.0 == selected)
                .ok_or_else(|| title_error("unknown Metadata Burn-in display rate"))?;
            Some((rate, mode))
        };
        let custom_start_frame = match required_enum(properties, paths.time_origin, time)?.as_str()
        {
            "original" => None,
            "custom_origin" => Some(required_int(properties, paths.start_frame, time)?),
            _ => return Err(title_error("unknown Metadata Burn-in time origin")),
        };
        Ok(Self {
            enabled: timecode::flag(properties, paths.enabled)?,
            field,
            position: position.to_array(),
            scale_percent: required_float(properties, paths.scale, time)?,
            track_id: clip_info::read_metadata_track(properties, paths.track)?,
            format,
            display_grid,
            offset_frames: required_int(properties, paths.offset, time)?,
            custom_start_frame,
        })
    }

    /// The selected picture owns the source clock even during a reverse retime.
    pub fn format_timecode(
        self,
        rate: Rational,
        counting: SmpteCountingMode,
        original_start_frame: i64,
        frame: i64,
    ) -> std::result::Result<String, DisplayTimecodeError> {
        if self.display_grid.is_none() {
            return self.label(rate, counting, original_start_frame, frame);
        }
        let time = TimelineTime::from_frame_position(crate::FramePosition::new(
            frame,
            Rational::new(rate.den, rate.num),
        ))?;
        self.format_timeline_time(rate, counting, original_start_frame, time)
    }

    /// Preserve subframe sequence time. Combine the physical source origin
    /// and elapsed time before the one rounding operation on the display grid.
    pub fn format_timeline_time(
        self,
        rate: Rational,
        counting: SmpteCountingMode,
        original_start_frame: i64,
        time: TimelineTime,
    ) -> std::result::Result<String, DisplayTimecodeError> {
        let (grid, mode) = self.display_grid.unwrap_or((rate, counting));
        let (elapsed, origin) = if self.custom_start_frame.is_none() && grid != rate {
            let offset = TimelineTime::from_frame_position(crate::FramePosition::new(
                original_start_frame,
                Rational::new(rate.den, rate.num),
            ))?;
            (time.checked_add(offset)?, 0)
        } else {
            (time, original_start_frame)
        };
        let frame = elapsed.to_frame_position(grid, crate::FrameRounding::Floor)?.frame;
        self.label(grid, mode, origin, frame)
    }

    fn label(
        self,
        rate: Rational,
        counting: SmpteCountingMode,
        original_start_frame: i64,
        frame: i64,
    ) -> std::result::Result<String, DisplayTimecodeError> {
        let start = self.custom_start_frame.unwrap_or(original_start_frame);
        let frame = frame
            .checked_add(self.offset_frames)
            .ok_or(DisplayTimecodeError::FrameOffsetOverflow)?;
        timecode::format_label(self.format, frame, rate, counting, start)
    }

    /// Format exact audio source time on its declared grid, or on the given
    /// owner grid when the recording supplies only a wall-clock origin.
    pub fn format_sound_timecode(
        self,
        recording: AudioSourceTimecode,
        source: SourceSampleTarget,
        sequence_rate: Rational,
        sequence_counting: SmpteCountingMode,
    ) -> std::result::Result<String, DisplayTimecodeError> {
        let (rate, counting) = self.display_grid.unwrap_or_else(|| {
            recording.grid().map_or((sequence_rate, sequence_counting), |grid| {
                (grid.frame_rate(), grid.mode())
            })
        });
        let frame = if self.custom_start_frame.is_some() {
            source.to_frame_position(rate)?
        } else {
            recording.frame_at(source, rate)?
        };
        self.label(rate, counting, 0, frame.frame)
    }
}

fn field_choices() -> Vec<super::ParameterEnumOption> {
    let mut fields = TitleClipInfoField::choices();
    fields.extend(enum_options(&[
        ("sequence_timecode", "Sequence timecode"),
        ("source_timecode", "Source timecode"),
        ("sound_timecode", "Sound timecode"),
    ]));
    fields
}

pub(super) fn descriptors() -> impl Iterator<Item = PropertyDescriptor> {
    let field = |path: &'static str, name, value| {
        let mut descriptor = PropertyDescriptor::new(path, name, value)
            .with_parameter_id(
                ParameterId::new(format!("mondrian.{path}")).expect("metadata line parameter ID"),
            )
            .with_animatable(false);
        let (_, control) = path.rsplit_once('.').expect("metadata line control name");
        descriptor.schema.message_id = format!("mondrian.title.metadata.{control}.label");
        descriptor
    };
    let numeric = |min, max, step| {
        ParameterNumericContract::closed(min, max, Some(step), ParameterInvalidValuePolicy::Reject)
            .expect("metadata line numeric contract")
    };
    const VERTICAL_ANCHORS: [f32; 5] = [0.93, 0.83, 0.73, 0.63, 0.53];
    TITLE_METADATA_LINE_PATHS
        .into_iter()
        .enumerate()
        .flat_map(move |(index, paths)| {
            let frames = || numeric(-1_000_000_000.0, 1_000_000_000.0, 1.0);
            [
                field(paths.enabled, "启用", PropertyValue::Bool(index == 0)),
                field(
                    paths.field,
                    "元数据",
                    PropertyValue::Enum(
                        if index == 0 {
                            "sequence_timecode"
                        } else {
                            "clip_name"
                        }
                        .into(),
                    ),
                )
                .with_enum_options(field_choices()),
                field(
                    paths.position,
                    "位置",
                    PropertyValue::Vec2([0.38, VERTICAL_ANCHORS[index]].into()),
                )
                .with_numeric_contract(ParameterUnit::Unitless, numeric(0.0, 1.0, 0.001)),
                field(paths.scale, "行大小", PropertyValue::Float(100.0))
                    .with_numeric_contract(ParameterUnit::Percent, numeric(1.0, 400.0, 1.0)),
                field(paths.track, "源轨道", PropertyValue::Text(String::new()))
                    .with_text_mode(ParameterTextMode::SingleLine),
                field(paths.format, "格式", PropertyValue::Enum("smpte".into())).with_enum_options(
                    enum_options(&[
                        ("smpte", "SMPTE"),
                        ("frames", "Frames"),
                        ("feet_35mm", "35 mm"),
                        ("feet_16mm", "16 mm"),
                    ]),
                ),
                field(
                    paths.display_rate,
                    "显示帧率",
                    PropertyValue::Enum("source_grid".into()),
                )
                .with_enum_options(display_rates()),
                field(
                    paths.time_origin,
                    "时间显示",
                    PropertyValue::Enum("original".into()),
                )
                .with_enum_options(enum_options(&[
                    ("original", "Original origin"),
                    ("custom_origin", "Custom origin"),
                ])),
                field(paths.offset, "偏移", PropertyValue::Int(0))
                    .with_numeric_contract(ParameterUnit::Unitless, frames()),
                field(paths.start_frame, "起始时间码", PropertyValue::Int(0))
                    .with_numeric_contract(ParameterUnit::Unitless, frames()),
            ]
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_burn_in_requires_the_full_canonical_menu_even_on_disabled_lines() {
        let title = crate::BasicTitle::new_metadata_burn_in("Arial").unwrap();
        let value = serde_json::to_value(&title).unwrap();
        let expected = field_choices().len();
        assert_eq!(expected, 16);
        for paths in TITLE_METADATA_LINE_PATHS {
            let menu = &value["properties"]["properties"][paths.field]["descriptor"]["schema"]
                ["enum_options"];
            assert_eq!(menu.as_array().unwrap().len(), expected);
            for count in 0..expected {
                let mut changed = value.clone();
                changed["properties"]["properties"][paths.field]["descriptor"]["schema"]
                    ["enum_options"]
                    .as_array_mut()
                    .unwrap()
                    .truncate(count);
                assert!(
                    serde_json::from_value::<crate::BasicTitle>(changed).is_err(),
                    "{} accepted {count} entries",
                    paths.field
                );
            }
            let mut reordered = value.clone();
            reordered["properties"]["properties"][paths.field]["descriptor"]["schema"]
                ["enum_options"]
                .as_array_mut()
                .unwrap()
                .swap(0, 1);
            assert!(serde_json::from_value::<crate::BasicTitle>(reordered).is_err());
            let mut changed = value.clone();
            changed["properties"]["properties"][paths.field]["descriptor"]["schema"]
                ["enum_options"][0]["key"] = serde_json::json!("changed");
            assert!(serde_json::from_value::<crate::BasicTitle>(changed).is_err());
        }
    }

    #[test]
    fn metadata_display_grid_resolves_origins_before_rounding_and_offsets_after() {
        let title = crate::BasicTitle::new_metadata_burn_in("Arial").unwrap();
        let mut line = title.metadata_lines().unwrap().unwrap()[0];
        let mode = SmpteCountingMode::NonDropFrame;
        line.format = TitleTimecodeFormat::Frames;
        line.display_grid = Some((Rational::FPS_24, mode));
        // Two separate conversions of 1/25 would each give zero.
        assert_eq!(
            line.format_timecode(Rational::FPS_25, mode, 1, 1).unwrap(),
            "1"
        );
        assert_eq!(
            line.format_timecode(Rational::FPS_25, mode, 0, -1).unwrap(),
            "-1"
        );
        line.display_grid = Some((Rational::FPS_60, mode));
        line.custom_start_frame = Some(100);
        line.offset_frames = -5;
        assert_eq!(
            line.format_timeline_time(
                Rational::FPS_25,
                mode,
                900,
                TimelineTime::new(1, 30).unwrap()
            )
            .unwrap(),
            "97"
        );
        let audio = AudioSourceTimecode::from_sample_count(10, 48000, None).unwrap();
        assert_eq!(
            line.format_sound_timecode(
                audio,
                SourceSampleTarget::strict_predecessor(TimelineTime::ZERO),
                Rational::FPS_25,
                mode
            )
            .unwrap(),
            "94"
        );
        line.display_grid = Some((Rational::FPS_2997, SmpteCountingMode::DropFrame));
        line.format = TitleTimecodeFormat::Smpte;
        line.offset_frames = 0;
        line.custom_start_frame = None;
        assert_eq!(
            line.format_timeline_time(
                Rational::FPS_25,
                mode,
                0,
                TimelineTime::new(6006, 100).unwrap()
            )
            .unwrap(),
            "00:01:00;02"
        );
    }

    #[test]
    fn sound_timecode_preserves_subframe_origin_and_reverse_edge_ownership() {
        let title = crate::BasicTitle::new_metadata_burn_in("Arial").unwrap();
        let mut line = title.metadata_lines().unwrap().unwrap()[0];
        let rate = Rational::FPS_2997;
        let mode = SmpteCountingMode::DropFrame;
        let sound = AudioSourceTimecode::from_sample_count(172_801_440, 48_000, Some((rate, mode)))
            .unwrap();
        let format = |line: TitleMetadataLine, source| {
            line.format_sound_timecode(
                sound,
                source,
                Rational::FPS_25,
                SmpteCountingMode::NonDropFrame,
            )
            .unwrap()
        };
        assert_eq!(
            format(line, SourceSampleTarget::covering(TimelineTime::ZERO)),
            "01:00:00;01"
        );
        let first_boundary = TimelineTime::new(107_894 * 1001, 30_000)
            .unwrap()
            .checked_sub(sound.origin())
            .unwrap();
        assert_eq!(
            format(line, SourceSampleTarget::covering(first_boundary)),
            "01:00:00;02"
        );
        assert_eq!(
            format(line, SourceSampleTarget::strict_predecessor(first_boundary)),
            "01:00:00;01",
        );
        line.custom_start_frame = Some(100);
        line.offset_frames = -1;
        line.format = TitleTimecodeFormat::Frames;
        assert_eq!(
            format(line, SourceSampleTarget::covering(TimelineTime::ZERO)),
            "99"
        );
    }
}
