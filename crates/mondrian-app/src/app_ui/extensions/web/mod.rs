//! A window owns browser sessions. Dock widgets own only their latest
//! presentation and input. Rebuilding the widget does not restart the engine.
mod source;
mod transport;

use super::{dock, Action, Localizer, Uuid};
use anyhow::Result;
use mondrian_ui_core::{
    EventContext, EventResult, LayoutConstraint, MouseButton, PaintContext, Point, Rect, Size,
    UiEvent, Widget, WidgetId,
};
use mondrian_ui_widgets::{Button, Label};
pub(super) use source::Web;
use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use transport::{Request, Worker};

#[derive(Clone, Debug)]
pub(super) struct Projection {
    pub activation: Uuid,
    input: Arc<source::Input>,
}

#[derive(PartialEq, Clone)]
struct Document {
    size: [u32; 2],
    density: f32,
    data: Arc<source::Input>,
    theme: Arc<mondrian_ui_theme::Theme>,
}

#[derive(PartialEq, Clone, Copy)]
enum Status {
    Loading,
    Ready,
    Scrolling,
    Unavailable,
    Failed,
}

// One absolute target per surface, even when the browser is still painting
// a previous position. Only a settled frame supplies the next scroll range.
#[derive(Default)]
struct Scroll {
    target: f64,
    limit: f64,
    pixels_per_point: f64,
    dirty: bool,
}

impl Scroll {
    fn advance(&mut self, delta: f32) -> bool {
        if !delta.is_finite() {
            return false;
        }
        let top = (self.target + f64::from(delta) * self.pixels_per_point).clamp(0., self.limit);
        if top == self.target {
            return false;
        }
        self.target = top;
        self.dirty = true;
        true
    }
}

pub(super) struct Surface {
    id: WidgetId,
    panel: Uuid,
    projection: Projection,
    key: String,
    bounds: Rect,
    scroll: Scroll,
    press: Option<[f32; 2]>,
    click: Option<[[f32; 2]; 2]>,
    status: Status,
    presented: Option<Uuid>,
    buttons: Vec<(usize, Button)>,
    retry: Button,
    retry_requested: Rc<Cell<bool>>,
    loading: Label,
    failed: Label,
}
impl Surface {
    pub fn new(panel: Uuid, projection: Projection, l: &Localizer) -> Self {
        let retry_requested = Rc::new(Cell::new(false));
        let request = retry_requested.clone();
        Self {
            retry_requested,
            retry: Button::new(l.text("extension-web-retry"))
                .on_local_activate(move || request.set(true)),
            id: WidgetId::new(),
            panel,
            projection,
            key: format!("extension.web.{panel}"),
            bounds: Rect::ZERO,
            scroll: Scroll::default(),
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
        let mut buttons = Vec::with_capacity(frame.layout.buttons.len());
        for transport::Placement(index, [l, t, r, b]) in &frame.layout.buttons {
            let command = self
                .projection
                .input
                .commands
                .get(*index)
                .ok_or_else(|| anyhow::anyhow!("invalid Web command index"))?;
            let mut control = Button::new(&command.title).enabled(command.enabled);
            control.on_click = Some(dock::invoke(control.id().0, &command.id));
            control.layout(Rect::new(
                bounds.x + l * bounds.width,
                bounds.y + t * bounds.height,
                (r - l) * bounds.width,
                (b - t) * bounds.height,
            ));
            buttons.push((*index, control));
        }
        self.scroll = Scroll {
            target: frame.layout.top,
            limit: frame.layout.limit,
            pixels_per_point: f64::from(frame.size[1]) / f64::from(bounds.height),
            dirty: false,
        };
        self.buttons = buttons;
        self.presented = Some(frame.serial);
        Ok(())
    }
    // A root can outlive multiple renderers. Only buttons on the current
    // bitmap own dispatch identities. Retry never reuses these identities.
    fn enabled_buttons<'a>(&'a self, command: &'a str) -> impl Iterator<Item = &'a Button> {
        self.buttons.iter().filter_map(move |(index, button)| {
            (self.status == Status::Ready
                && button.is_enabled()
                && self.projection.input.commands[*index].id == command)
                .then_some(button)
        })
    }

    pub(super) fn accepts(&self, sender: Uuid, command: &str) -> bool {
        self.enabled_buttons(command).any(|b| b.id().0 == sender)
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
        let size = self.retry.measure(LayoutConstraint::loose(bounds.width, bounds.height));
        let height = size.height.min(bounds.height);
        self.failed.layout(Rect::new(
            bounds.x,
            bounds.y,
            bounds.width,
            (bounds.height - height).max(0.),
        ));
        self.retry.layout(Rect::new(
            bounds.x,
            bounds.y + bounds.height - height,
            bounds.width,
            height,
        ));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::MouseWheel { position, delta, modifiers } = event
            && matches!(self.status, Status::Ready | Status::Scrolling)
            && !modifiers.shift
            && self.bounds.contains(*position)
            && self.scroll.advance(*delta)
        {
            if self.press.take().is_some() {
                ctx.release_pointer_capture(self.id);
            }
            self.click = None;
            self.status = Status::Scrolling;
            ctx.request_repaint();
            return EventResult::Handled;
        }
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
        match self.status {
            Status::Ready => self.buttons.len(),
            Status::Failed => 1,
            _ => 0,
        }
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match self.status {
            Status::Ready => Some(&self.buttons.get(index)?.1),
            Status::Failed if index == 0 => Some(&self.retry),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match self.status {
            Status::Ready => Some(&mut self.buttons.get_mut(index)?.1),
            Status::Failed if index == 0 => Some(&mut self.retry),
            _ => None,
        }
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
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn paint(&self, ctx: &mut PaintContext) {
        ctx.push_clip(self.bounds);
        match self.status {
            Status::Ready | Status::Scrolling => {
                ctx.encoder.draw_external_texture(
                    &self.key,
                    self.bounds,
                    Rect::new(0., 0., 1., 1.),
                    mondrian_core::Color::WHITE,
                );
                if self.status == Status::Ready {
                    for (_, button) in &self.buttons {
                        button.paint_focus_indicator(ctx);
                    }
                }
            }
            Status::Loading => self.loading.paint(ctx),
            Status::Unavailable => self.failed.paint(ctx),
            Status::Failed => {
                self.failed.paint(ctx);
                self.retry.paint(ctx);
            }
        }
        ctx.pop_clip();
    }
}

pub(in crate::app_ui) struct Frame {
    pub key: String,
    pub serial: Uuid,
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
    layout: transport::Layout,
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
        if !interactive {
            view.scroll.dirty = false;
        }
        let retry = view.retry_requested.replace(false);
        if self.failed {
            if !interactive || !retry {
                return Ok(Status::Failed);
            }
            *self = Self::default();
        }
        if self.worker.is_none() {
            self.worker = supervisors.start()?;
            if self.worker.is_none() {
                poll.pending = true;
                return Ok(Status::Loading);
            }
        }
        // Check the deadline before consuming a late reply, including when
        // the UI itself was paused until after the request expired.
        if self
            .pending
            .as_ref()
            .is_some_and(|(_, start)| start.elapsed() >= Duration::from_secs(10))
        {
            if let Some(worker) = &self.worker {
                worker.interrupt();
            }
            anyhow::bail!("Web panel deadline");
        }
        if let Some((Pending::Click(sender), _)) = &mut self.pending
            && (!interactive
                || view.status != Status::Ready
                || view.presented.is_none()
                || self.shown.as_ref() != Some(&doc))
        {
            *sender = None;
        }
        if let Some(worker) = &self.worker
            && let Some(transport::Reply { data: bytes, layout }) = worker.poll()?
        {
            let (pending, _) =
                self.pending.take().ok_or_else(|| anyhow::anyhow!("unsolicited Web reply"))?;
            match pending {
                Pending::Render(rendered) if rendered == doc => {
                    self.frame = Some(Frame {
                        key: view.key.clone(),
                        serial: Uuid::new_v4(),
                        size: doc.size,
                        pixels: bytes,
                        layout,
                    });
                    self.shown = Some(rendered);
                    poll.repaint = true;
                }
                Pending::Click(Some(sender))
                    if sender == view.id && !bytes.is_empty() && interactive =>
                {
                    let command = std::str::from_utf8(&bytes)?;
                    let action = view
                        .enabled_buttons(command)
                        .find_map(|b| b.on_click.clone())
                        .ok_or_else(|| anyhow::anyhow!("unavailable Web control"))?;
                    poll.actions.push(action);
                }
                _ => {}
            }
        }
        if self.pending.is_none() && self.shown.as_ref() != Some(&doc) {
            self.shown = None;
            self.frame = None;
            let request = Request::Render {
                size: doc.size,
                input: doc.data.clone(),
                style: source::style(&doc.theme, doc.density),
            };
            self.submit(request, Pending::Render(doc.clone()))?;
        } else if self.pending.is_none() && interactive && view.scroll.dirty {
            view.scroll.dirty = false;
            self.submit(
                Request::Scroll { size: doc.size, top: view.scroll.target },
                Pending::Render(doc.clone()),
            )?;
        } else if let Some(points) = click.filter(|_| interactive && self.pending.is_none()) {
            self.submit(Request::Click(points), Pending::Click(Some(view.id)))?;
        }
        poll.pending |= self.pending.is_some();
        Ok(if self.shown.as_ref() == Some(&doc) {
            // A scroll keeps the last bitmap until its replacement arrives.
            // Never expose stale button identities while the viewport moves.
            if view.scroll.dirty || matches!(self.pending, Some((Pending::Render(_), _))) {
                return Ok(Status::Scrolling);
            }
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

    #[cfg(test)]
    pub(super) fn interrupt_browser(&self, panel: Uuid) {
        let session = &self.live[&(panel, super::current().unwrap().token)];
        session.worker.as_ref().unwrap().interrupt();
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
                Status::Unavailable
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
                Status::Unavailable
            };
            if status != Status::Scrolling {
                view.scroll.dirty = false;
            }
            if status != Status::Ready {
                view.presented = None;
                view.buttons.clear();
            }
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
