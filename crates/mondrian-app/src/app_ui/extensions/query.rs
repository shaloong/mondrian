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

pub(super) struct Row<'a> {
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
    map_selected(state, max, |clip, video, _| {
        let visual = time.filter(|_| video).and_then(|t| Visual::at(clip, t));
        Some(Row { clip, visual, display, duration })
    })
}

impl Timing {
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
                let label = l.text(match timing {
                    Timing::TimelineStart => "extension-timeline-start",
                    Timing::TimelineEnd => "extension-timeline-end",
                    Timing::Duration => "extension-duration",
                });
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
