//! A right click selects through the editor first. Only build commands on
//! the resulting selection (which can include a complete link group).
use crate::app::{
    product_action::TimelineEditScope,
    ui_actions::{
        timeline_select_clip_action, TimelineClipSelectionModePayload, TimelineSelectClipPayload,
        APP_SHELL_NAMESPACE,
    },
    AppState,
};
use mondrian_core::types::ClipId;
use mondrian_editor_state::Action;
use mondrian_ui_core::types::Point;
use mondrian_ui_widgets::TimelineClipRef;
use serde::{Deserialize, Serialize};

const NAME: &str = "timeline-clip-menu";

pub(super) fn request(
    scope: TimelineEditScope,
    hit: TimelineClipRef,
    clip: ClipId,
    position: Point,
) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.into(),
        name: NAME.into(),
        payload: serde_json::json!(Request {
            scope,
            clip,
            track: hit.track_index,
            index: hit.clip_index,
            position: [position.x, position.y],
        }),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    scope: TimelineEditScope,
    pub clip: ClipId,
    track: usize,
    index: usize,
    position: [f32; 2],
}

impl Request {
    pub(super) fn decode(action: &Action) -> Option<serde_json::Result<Self>> {
        match action {
            Action::Custom { namespace, name, payload }
                if namespace == APP_SHELL_NAMESPACE && name == NAME =>
            {
                Some(serde_json::from_value(payload.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn hit(&self) -> TimelineClipRef {
        TimelineClipRef { track_index: self.track, clip_index: self.index }
    }

    pub(super) fn position(&self) -> Point {
        Point::new(self.position[0], self.position[1])
    }

    pub(super) fn current(&self, state: &AppState) -> bool {
        self.scope.current(state)
    }

    pub(super) fn select(&self) -> Action {
        timeline_select_clip_action(TimelineSelectClipPayload {
            clip_id: self.clip,
            mode: TimelineClipSelectionModePayload::Preserve,
        })
    }
}
