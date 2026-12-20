//! A window owns browser sessions. Dock widgets own only their latest
//! presentation and input. Rebuilding the widget does not restart the engine.
mod source;
mod transport;

use super::{dock, Action, Localizer, Uuid};
use anyhow::{ensure, Result};
use mondrian_ui_core::{
    EventContext, EventResult, LayoutConstraint, MouseButton, PaintContext, Point, Rect, Size,
    UiEvent, Widget, WidgetId,
};
use mondrian_ui_widgets::{Button, Label};
pub(super) use source::Web;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use transport::{Request, Worker};

#[derive(Clone, Debug)]
pub(super) struct Projection {
    pub activation: Uuid,
    input: Arc<str>,
    commands: Arc<[source::Command]>,
}

#[derive(PartialEq, Clone)]
struct Document {
    size: [u32; 2],
    density: f32,
    data: Arc<str>,
    theme: Arc<mondrian_ui_theme::Theme>,
}

#[derive(PartialEq, Clone, Copy)]
enum Status {
    Loading,
    Ready,
    Failed,
}

pub(super) struct Surface {
    id: WidgetId,
    panel: Uuid,
    projection: Projection,
    key: String,
    bounds: Rect,
    press: Option<[f32; 2]>,
    click: Option<[[f32; 2]; 2]>,
    status: Status,
    presented: Option<Uuid>,
    buttons: Vec<Button>,
    loading: Label,
    failed: Label,
}
impl Surface {
    pub fn new(panel: Uuid, projection: Projection, l: &Localizer) -> Self {
        Self {
            id: WidgetId::new(),
            panel,
            projection,
            key: format!("extension.web.{panel}"),
            bounds: Rect::ZERO,
            press: None,
            click: None,
            status: Status::Loading,
            presented: None,
            buttons: Vec::new(),
            loading: Label::new(l.text("extension-web-loading")),
            failed: Label::new(l.text("extension-web-unavailable")),
        }
    }
    // A frame and its focus order are one snapshot. A remounted widget may
    // reuse the bitmap but must bind new actions to its own surface identity.
    fn present(&mut self, frame: &Frame) -> Result<()> {
        if self.presented == Some(frame.serial) {
            return Ok(());
        }
        let bounds = self.bounds;
        let mut buttons = Vec::with_capacity(frame.buttons.len());
        for transport::Placement(index, [l, t, r, b]) in &frame.buttons {
            let command = self
                .projection
                .commands
                .get(*index)
                .ok_or_else(|| anyhow::anyhow!("invalid Web command index"))?;
            let mut control = Button::new(&command.title)
                .enabled(command.enabled)
                .on_click(dock::invoke(self.id.0, &command.id));
            control.layout(Rect::new(
                bounds.x + l * bounds.width,
                bounds.y + t * bounds.height,
                (r - l) * bounds.width,
                (b - t) * bounds.height,
            ));
            buttons.push(control);
        }
        self.buttons = buttons;
        self.presented = Some(frame.serial);
        Ok(())
    }
    fn position(&self, p: Point) -> [f32; 2] {
        [
            (p.x - self.bounds.x) / self.bounds.width,
            (p.y - self.bounds.y) / self.bounds.height,
        ]
    }
    fn document(&self, density: f32, max_dimension: u32) -> Option<Document> {
        let w = self.bounds.width;
        let h = self.bounds.height;
        if !w.is_finite()
            || !h.is_finite()
            || w < 1.
            || h < 1.
            || !density.is_finite()
            || density <= 0.
        {
            return None;
        }
        let size = [(w * density).round() as u32, (h * density).round() as u32];
        if size.contains(&0)
            || size.iter().any(|n| *n > max_dimension)
            || size[0] * size[1] > 4_194_304
        {
            return None;
        }
        Some(Document {
            size,
            density,
            data: self.projection.input.clone(),
            theme: mondrian_ui_theme::current_theme(),
        })
    }
}

impl Widget for Surface {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, c: LayoutConstraint) -> Size {
        c.constrain(Size::new(360., 260.))
    }
    fn layout(&mut self, bounds: Rect) {
        if self.bounds != bounds {
            self.status = Status::Loading;
            self.presented = None;
            self.click = None;
            self.press = None;
        }
        self.bounds = bounds;
        self.loading.layout(bounds);
        self.failed.layout(bounds);
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if self.status != Status::Ready {
            return EventResult::Ignored;
        }
        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if self.bounds.contains(*position) =>
            {
                self.press = Some(self.position(*position));
                ctx.request_pointer_capture(self.id);
                EventResult::Handled
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. }
                if self.press.is_some() =>
            {
                ctx.release_pointer_capture(self.id);
                let down = self.press.take().unwrap();
                if self.bounds.contains(*position) {
                    self.click = Some([down, self.position(*position)]);
                }
                EventResult::Handled
            }
            UiEvent::FocusLost => {
                self.press = None;
                self.click = None;
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }
    fn child_count(&self) -> usize {
        if self.status == Status::Ready {
            self.buttons.len()
        } else {
            0
        }
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        (index < self.child_count()).then(|| &self.buttons[index] as &dyn Widget)
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        if index >= self.child_count() {
            return None;
        }
        Some(&mut self.buttons[index])
    }
    // Tab, keyboard activation and accessibility use the same Button as
    // native tools. Pointer presses still need DOM hit testing (CSS clipping,
    // overlap and transforms cannot be represented by native rectangles).
    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::MouseDown { .. } | UiEvent::MouseUp { .. } => self.event(event, ctx),
            _ => EventResult::Ignored,
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn paint(&self, ctx: &mut PaintContext) {
        ctx.push_clip(self.bounds);
        match self.status {
            Status::Ready => {
                ctx.encoder.draw_external_texture(
                    &self.key,
                    self.bounds,
                    Rect::new(0., 0., 1., 1.),
                    mondrian_core::Color::WHITE,
                );
                for button in &self.buttons {
                    button.paint_focus_indicator(ctx);
                }
            }
            Status::Loading => self.loading.paint(ctx),
            Status::Failed => self.failed.paint(ctx),
        }
        ctx.pop_clip();
    }
}

pub(in crate::app_ui) struct Frame {
    pub key: String,
    pub serial: Uuid,
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
    buttons: Vec<transport::Placement>,
}

enum Pending {
    Render(Document),
    Click(Option<WidgetId>),
}

#[derive(Default)]
struct Session {
    worker: Option<Worker>,
    pending: Option<(Pending, Instant)>,
    shown: Option<Document>,
    frame: Option<Frame>,
    failed: bool,
}
impl Session {
    fn submit(&mut self, request: Request, pending: Pending) -> Result<()> {
        self.worker.as_ref().expect("active session").submit(request)?;
        self.pending = Some((pending, Instant::now()));
        Ok(())
    }

    fn update(
        &mut self,
        view: &mut Surface,
        doc: Document,
        poll: &mut Poll,
        interactive: bool,
        supervisors: &mut transport::Supervisors,
    ) -> Result<Status> {
        let click = view.click.take();
        if self.failed {
            return Ok(Status::Failed);
        }
        if self.worker.is_none() {
            self.worker = supervisors.start()?;
            if self.worker.is_none() {
                poll.pending = true;
                return Ok(Status::Loading);
            }
        }
        if let Some((Pending::Click(sender), _)) = &mut self.pending {
            if !interactive || self.shown.as_ref() != Some(&doc) {
                *sender = None;
            }
        }
        if let Some(worker) = &self.worker {
            if let Some(transport::Reply { data: bytes, buttons }) = worker.poll()? {
                let (pending, _) =
                    self.pending.take().ok_or_else(|| anyhow::anyhow!("unsolicited Web reply"))?;
                match pending {
                    Pending::Render(rendered) if rendered == doc => {
                        self.frame = Some(Frame {
                            key: view.key.clone(),
                            serial: Uuid::new_v4(),
                            size: doc.size,
                            pixels: bytes,
                            buttons,
                        });
                        self.shown = Some(rendered);
                        poll.repaint = true;
                    }
                    Pending::Click(Some(sender))
                        if sender == view.id && !bytes.is_empty() && interactive =>
                    {
                        let command = std::str::from_utf8(&bytes)?;
                        poll.actions.push(dock::invoke(sender.0, command));
                    }
                    _ => {}
                }
            }
        }
        if let Some((_, start)) = &self.pending {
            ensure!(
                start.elapsed() < Duration::from_secs(10),
                "Web panel deadline"
            );
        } else if self.shown.as_ref() != Some(&doc) {
            self.shown = None;
            self.frame = None;
            let request = Request::Render {
                size: doc.size,
                document: source::document(&doc.data, doc.density),
            };
            self.submit(request, Pending::Render(doc.clone()))?;
        } else if let Some(points) = click.filter(|_| interactive) {
            self.submit(Request::Click(points), Pending::Click(Some(view.id)))?;
        }
        poll.pending |= self.pending.is_some();
        Ok(if self.shown.as_ref() == Some(&doc) {
            view.present(self.frame.as_ref().expect("shown document has a frame"))?;
            Status::Ready
        } else {
            Status::Loading
        })
    }
}

pub(in crate::app_ui) struct Panels {
    max_dimension: u32,
    live: HashMap<(Uuid, Uuid), Session>,
    supervisors: transport::Supervisors,
}

#[derive(Default)]
pub(in crate::app_ui) struct Poll {
    pub actions: Vec<Action>,
    pub repaint: bool,
    pub pending: bool,
}

fn visit(widget: &mut dyn Widget, each: &mut impl FnMut(&mut Surface)) {
    if let Some(panel) = widget.as_any_mut().and_then(|a| a.downcast_mut::<Surface>()) {
        each(panel);
        return;
    }
    if widget
        .panel_kind()
        .is_some_and(|kind| !matches!(kind, mondrian_editor_state::state::PanelKind::Extension(_)))
    {
        return;
    }
    for i in 0..widget.child_count() {
        if let Some(child) = widget.child_mut(i) {
            visit(child, each);
        }
    }
}

impl Drop for Panels {
    fn drop(&mut self) {
        if !self.shutdown() {
            tracing::warn!("Web panel teardown exceeded grace period");
        }
    }
}

impl Panels {
    pub fn new(max_texture_dimension_2d: u32) -> Self {
        Self {
            max_dimension: max_texture_dimension_2d.min(4096),
            live: HashMap::new(),
            supervisors: Default::default(),
        }
    }

    pub(super) fn shutdown(&mut self) -> bool {
        self.clear();
        self.supervisors.drain()
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.live.values().filter_map(|s| s.frame.as_ref())
    }
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
    pub fn clear(&mut self) {
        self.live.clear();
    }
    pub fn poll(&mut self, dock: &mut dyn Widget, density: f32, interactive: bool) -> Poll {
        let mut result = Poll::default();
        let mut mounted = Vec::new();
        let token = super::current().map(|s| s.token);
        visit(dock, &mut |view| {
            let key = (view.panel, view.projection.activation);
            let status = if token != Some(key.1) || mounted.len() >= transport::MAX_BROWSERS {
                Status::Failed
            } else if let Some(doc) = view.document(density, self.max_dimension) {
                mounted.push(key);
                let session = self.live.entry(key).or_default();
                session
                    .update(view, doc, &mut result, interactive, &mut self.supervisors)
                    .unwrap_or_else(|error| {
                        tracing::warn!(%error,"Web panel unavailable");
                        *session = Session { failed: true, ..Session::default() };
                        Status::Failed
                    })
            } else {
                Status::Failed
            };
            if !interactive || status != Status::Ready {
                view.press = None;
                view.click = None;
            }
            if status != view.status {
                view.status = status;
                result.repaint = true;
            }
        });
        self.live.retain(|key, _| mounted.contains(key));
        result
    }
}
