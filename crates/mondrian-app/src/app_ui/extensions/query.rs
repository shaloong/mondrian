//! Selection queries serve both localized panels and exact batch inputs. A
//! read never acquires an edit target, even when a command shares the panel.
use super::{
    broker::{map_selected, Field, Setting, Visual},
    AppState, Localizer,
};
use mondrian_core::{FrameRounding, TimelineDisplayContract, TimelineDisplaySettings};
use mondrian_timeline::Clip;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Query {
    Transform(Field),
    Timing(Timing),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Timing {
    TimelineStart,
    TimelineEnd,
    Duration,
}

pub(super) const MAX_ROWS: usize = mondrian_extension_runtime::batch::MAX_ROWS;

// Track metadata is available to read-only projections, never to the numeric
// Wasm ABI. Both surfaces use the same transform and exact time queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Readout {
    Value(Query),
    Track(TrackField),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TrackField {
    TrackKind,
    TrackLocked,
}

pub(super) struct Row<'a> {
    video: bool,
    locked: bool,
    clip: &'a Clip,
    visual: Option<Visual<'a>>,
    display: Option<TimelineDisplayContract>,
    duration: Option<TimelineDisplayContract>,
}

pub(super) fn rows(state: &AppState, max: usize) -> Option<Vec<Row<'_>>> {
    let seq = state.active_sequence()?;
    let time = state.current_timeline_time().ok().map(|t| t.unwrap_or(seq.playhead));
    let display = seq.settings.timeline_display_contract().ok();
    // A duration is a span, never a position relative to the timecode origin.
    let duration = TimelineDisplaySettings {
        timecode_start_frame: 0,
        ..seq.settings.timeline_display
    }
    .resolve(seq.settings.frame_rate)
    .ok();
    map_selected(state, max, |clip, video, locked| {
        let visual = time.filter(|_| video).and_then(|t| Visual::at(clip, t));
        Some(Row { video, locked, clip, visual, display, duration })
    })
}

impl Timing {
    fn label(self, l: &Localizer) -> String {
        l.text(match self {
            Timing::TimelineStart => "extension-timeline-start",
            Timing::TimelineEnd => "extension-timeline-end",
            Timing::Duration => "extension-duration",
        })
    }

    pub(super) fn value(self, clip: &Clip) -> Option<mondrian_core::TimelineTime> {
        match self {
            Self::TimelineStart => Some(clip.position),
            Self::TimelineEnd => clip.end_position().ok(),
            Self::Duration => Some(clip.duration),
        }
    }
}

impl Query {
    pub(super) fn display(self, l: &Localizer, row: Option<&Row<'_>>) -> String {
        match self {
            Self::Transform(field) => {
                let setting = row.and_then(|r| r.visual.as_ref()?.sample(field));
                display_value(l, field, setting)
            }
            Self::Timing(timing) => {
                let label = timing.label(l);
                let value = row.and_then(|r| {
                    let time = timing.value(r.clip)?;
                    let display = match timing {
                        Timing::TimelineStart | Timing::TimelineEnd => r.display?,
                        Timing::Duration => r.duration?,
                    };
                    display.format_timeline_time(time, FrameRounding::Nearest).ok()
                });
                format!("{label}  {}", value.as_deref().unwrap_or("—"))
            }
        }
    }
}

fn display_value(l: &Localizer, field: Field, setting: Option<Setting>) -> String {
    let label = field_label(l, field);
    let value = match setting {
        Some(Setting::Position([x, y]) | Setting::Anchor([x, y])) => {
            format!("{x:.1}, {y:.1} px")
        }
        Some(Setting::Scale([x, y])) => format!("{:.1}%, {:.1}%", x * 100., y * 100.),
        Some(Setting::RotationDegrees(v)) => format!("{v:.1}°"),
        Some(Setting::Opacity(v)) => format!("{:.1}%", v * 100.),
        None => "—".to_owned(),
    };
    format!("{label}  {value}")
}

pub(super) fn field_label(l: &Localizer, field: Field) -> String {
    l.text(match field {
        Field::Position => "extension-position",
        Field::Scale => "extension-scale",
        Field::RotationDegrees => "extension-rotation",
        Field::Anchor => "extension-anchor",
        Field::Opacity => "extension-opacity",
    })
}

impl Readout {
    pub(super) fn label(self, l: &Localizer) -> String {
        match self {
            Self::Value(Query::Transform(field)) => field_label(l, field),
            Self::Value(Query::Timing(timing)) => timing.label(l),
            Self::Track(TrackField::TrackKind) => l.text("extension-track-kind-field"),
            Self::Track(TrackField::TrackLocked) => l.text("extension-track-locked-field"),
        }
    }

    pub(super) fn display(self, l: &Localizer, row: Option<&Row<'_>>) -> String {
        let label = match self {
            Self::Value(query) => return query.display(l, row),
            Self::Track(TrackField::TrackKind) => row.map(|r| {
                if r.video {
                    "status-video-track"
                } else {
                    "status-audio-track"
                }
            }),
            Self::Track(TrackField::TrackLocked) => row.map(|r| {
                if r.locked {
                    "extension-track-locked"
                } else {
                    "extension-track-unlocked"
                }
            }),
        };
        label.map(|key| l.text(key)).unwrap_or_else(|| "—".to_owned())
    }

    pub(super) fn cell(self, row: &Row<'_>) -> Option<Cell> {
        Some(match self {
            Self::Value(Query::Timing(timing)) => {
                let time = timing.value(row.clip)?;
                // Keep both i64 components exact in JSON readers that use doubles.
                Cell::Seconds {
                    numerator: time.numerator().to_string(),
                    denominator: time.denominator().to_string(),
                }
            }
            Self::Value(Query::Transform(_)) if !row.video => Cell::NotApplicable,
            Self::Value(Query::Transform(field)) => match row.visual.as_ref()?.sample(field)? {
                Setting::Opacity(v) | Setting::RotationDegrees(v) => Cell::Scalar(v),
                Setting::Position(v) | Setting::Anchor(v) | Setting::Scale(v) => Cell::Pair(v),
            },
            Self::Track(TrackField::TrackKind) => {
                Cell::Kind(if row.video { "video" } else { "audio" })
            }
            Self::Track(TrackField::TrackLocked) => Cell::Locked(row.locked),
        })
    }
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Cell {
    Seconds {
        numerator: String,
        denominator: String,
    },
    Kind(&'static str),
    Locked(bool),
    Scalar(f32),
    Pair([f32; 2]),
    NotApplicable,
}
