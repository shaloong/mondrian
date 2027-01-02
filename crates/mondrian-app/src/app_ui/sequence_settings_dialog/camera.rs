//! Active camera edits share the sequence settings transaction and its undo.
use super::{sequence_text, AppUiSequenceSettingsDraft, Localizer};
use crate::app::ui_actions::{
    app_shell_sequence_settings_draft_changed_action, SceneCameraDraftEdit as Edit,
    SequenceSettingsDraftUpdatePayload,
};
use mondrian_core::{FramePosition, Rational, TimelineTime};
use mondrian_timeline::{scene_camera::SceneCamera, Sequence};
use mondrian_ui_core::{
    types::*,
    widget::{EventContext, PaintContext},
    EventResult, Widget,
};
use mondrian_ui_widgets::{Button, Label, NumberInput};

#[derive(Clone, Debug)]
pub(super) struct CameraDraft {
    camera: SceneCamera,
    frame: i64,
    time_base: Rational,
    changed: bool,
}
impl AppUiSequenceSettingsDraft {
    pub(crate) fn at_camera_frame(mut self, frame: i64) -> Self {
        self.camera.frame = frame;
        self
    }
}
impl CameraDraft {
    pub(super) fn new(sequence: &Sequence) -> Self {
        Self {
            camera: sequence.scene_camera.clone(),
            frame: 0,
            time_base: sequence.time_base(),
            changed: false,
        }
    }
    fn time(&self) -> Option<TimelineTime> {
        TimelineTime::from_frame_position(FramePosition::new(self.frame, self.time_base)).ok()
    }
    pub(super) fn into_edit(self) -> Option<SceneCamera> {
        self.changed.then_some(self.camera)
    }
    pub(super) fn edit(&mut self, edit: Edit) {
        let Some(time) = self.time() else { return };
        if matches!(edit, Edit::Reset) {
            self.camera = SceneCamera::default();
            self.changed = true;
            return;
        }
        if self.camera.is_solved() {
            return;
        }
        let mut pose = self.camera.manual_pose(time);
        let keyed = self.camera.has_key(time);
        match edit {
            Edit::ToggleKey => {
                self.changed |= if keyed {
                    self.camera.remove_key(time)
                } else {
                    self.camera.set_manual_pose(Some(time), pose).is_ok()
                };
                return;
            }
            Edit::Yaw(v) => pose.yaw = v,
            Edit::Pitch(v) => pose.pitch = v,
            Edit::Roll(v) => pose.roll = v,
            Edit::HorizontalFov(v) => pose.horizontal_fov = v,
            Edit::Reset => return,
        }
        self.changed |= self.camera.set_manual_pose(keyed.then_some(time), pose).is_ok();
    }
}
fn action(edit: Edit) -> mondrian_editor_state::Action {
    app_shell_sequence_settings_draft_changed_action(
        SequenceSettingsDraftUpdatePayload::SceneCamera(edit),
    )
}
pub(super) struct CameraEditor {
    id: WidgetId,
    bounds: Rect,
    mode: Label,
    fields: Vec<(Label, NumberInput<f64>)>,
    key: Button,
    reset: Button,
}
impl CameraEditor {
    pub(super) fn new(draft: &CameraDraft, localizer: Option<&Localizer>) -> Self {
        let text = |key, fallback| sequence_text(localizer, key, fallback);
        let c = &draft.camera;
        let solved = c.is_solved();
        let time = draft.time();
        let keyed = time.is_some_and(|t| c.has_key(t));
        let editable = time.is_some() && !solved && (keyed || c.sample_count() == 0);
        let label = if solved {
            text("sequence-camera-solved", "已应用跟踪相机")
        } else {
            text("sequence-camera-manual", "手动相机")
        };
        let mode = Label::new(format!(
            "{} · {} {}",
            label,
            text("sequence-camera-frame", "序列帧"),
            draft.frame
        ))
        .with_padding(0., 0.);
        let pose = c.manual_pose(time.unwrap_or(TimelineTime::ZERO));
        let mut fields = Vec::new();
        if !solved {
            let mut add =
                |label: String, value: f64, min: f64, max: f64, change: fn(f64) -> Edit| {
                    let mut input = NumberInput::new(value, min, max)
                        .with_decimals(3)
                        .with_step(1.)
                        .enabled(editable)
                        .on_change(move |value| action(change(value)));
                    input.set_accessible_name(Some(label.clone()));
                    fields.push((Label::new(label).muted().with_padding(0., 0.), input));
                };
            add(
                text("sequence-camera-yaw", "水平转角 (°)"),
                pose.yaw,
                -1e6,
                1e6,
                Edit::Yaw,
            );
            add(
                text("sequence-camera-pitch", "俯仰角 (°)"),
                pose.pitch,
                -1e6,
                1e6,
                Edit::Pitch,
            );
            add(
                text("sequence-camera-roll", "滚转角 (°)"),
                pose.roll,
                -1e6,
                1e6,
                Edit::Roll,
            );
            add(
                text("sequence-camera-fov", "水平视场 (°)"),
                pose.horizontal_fov,
                0.01,
                179.99,
                Edit::HorizontalFov,
            );
        }
        let key = Button::new(if keyed {
            text("sequence-camera-key-remove", "删除关键帧")
        } else {
            text("sequence-camera-key-add", "添加关键帧")
        })
        .enabled(
            !solved
                && time.is_some()
                && (keyed
                    || c.sample_count() < mondrian_timeline::scene_camera::MAX_CAMERA_SAMPLES),
        )
        .on_click(Some(action(Edit::ToggleKey)));
        let reset = Button::new(text("sequence-camera-reset", "重置为手动相机"))
            .on_click(Some(action(Edit::Reset)));
        Self {
            id: WidgetId::new(),
            bounds: Rect::ZERO,
            mode,
            fields,
            key,
            reset,
        }
    }
}
impl Widget for CameraEditor {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, c: LayoutConstraint) -> Size {
        c.constrain(Size::new(620., 210.))
    }
    fn layout(&mut self, b: Rect) {
        self.bounds = b;
        let width = ((b.width - 12.) * 0.5).max(0.);
        self.mode.layout(Rect::new(b.x, b.y, b.width, 24.));
        for (i, (label, field)) in self.fields.iter_mut().enumerate() {
            let x = b.x + (i % 2) as f32 * (width + 12.);
            let y = b.y + 35. + (i / 2) as f32 * 55.;
            label.layout(Rect::new(x, y, width, 18.));
            field.layout(Rect::new(x, y + 18., width, 28.));
        }
        self.key.layout(Rect::new(b.x, b.y + 155., width, 30.));
        self.reset.layout(Rect::new(b.x + width + 12., b.y + 155., width, 30.));
    }
    fn hit_test(&self, p: Point) -> bool {
        self.bounds.contains(p)
    }
    fn child_count(&self) -> usize {
        self.fields.len() + 2
    }
    fn child(&self, i: usize) -> Option<&dyn Widget> {
        match i {
            0 => Some(&self.key),
            1 => Some(&self.reset),
            _ => Some(&self.fields.get(i - 2)?.1),
        }
    }
    fn child_mut(&mut self, i: usize) -> Option<&mut dyn Widget> {
        match i {
            0 => Some(&mut self.key),
            1 => Some(&mut self.reset),
            _ => Some(&mut self.fields.get_mut(i - 2)?.1),
        }
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.mode.paint(ctx);
        for (label, field) in &self.fields {
            label.paint(ctx);
            field.paint(ctx);
        }
        self.key.paint(ctx);
        self.reset.paint(ctx);
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        for i in 0..self.child_count() {
            if let Some(w) = self.child_mut(i)
                && w.event(event, ctx) == EventResult::Handled
            {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scene_camera_is_keyed_on_the_playhead_only_inside_the_draft() {
        let sequence = Sequence::new("Camera");
        let mut draft = AppUiSequenceSettingsDraft::from_sequence(&sequence).at_camera_frame(12);
        assert!(draft.clone().into_payload().scene_camera.is_none());
        draft.camera.edit(Edit::ToggleKey);
        draft.camera.edit(Edit::Yaw(45.));
        draft.camera.edit(Edit::HorizontalFov(60.));
        let time = draft.camera.time().unwrap();
        let camera = draft.into_payload().scene_camera.unwrap();
        assert!(camera.has_key(time));
        assert_eq!(camera.manual_pose(time).yaw, 45.);
        assert_eq!(camera.sample_at(time).horizontal_fov, 60.);
        assert!(sequence.scene_camera.is_default());
    }
}
