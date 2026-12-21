//! A window owns browser sessions. Dock widgets own only their latest
//! presentation and input. Rebuilding the widget does not restart the engine.
mod field;
mod guest;
mod markup;
mod scroll;
mod search;
mod source;
mod transport;
pub(super) use transport::verify_runtime;

use super::{dock, Action, Localizer, Uuid};
use anyhow::Result;
use field::Field;
use mondrian_ui_core::{
    EventContext, EventResult, LayoutConstraint, MouseButton, PaintContext, Point, Rect, Size,
    UiEvent, Widget, WidgetId,
};
use mondrian_ui_widgets::{Button, Label};
use scroll::Scroll;
use search::Search;
pub(super) use source::Web;
use std::{
    cell::Cell,
    collections::HashMap,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use transport::{Request, Worker};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Projection {
    pub activation: Uuid,
    pub(super) project: Option<super::AuthoringSessionId>,
    pub(super) provider: super::provider::WebProvider,
    command_search: bool,
    input: Arc<source::Input>,
}

impl Projection {
    pub(super) fn has_fields(&self) -> bool {
        !self.input.fields.is_empty()
    }
}

#[derive(PartialEq, Clone)]
struct Document {
    size: [u32; 2],
    density: f32,
    data: Arc<source::Input>,
    visible: Option<Arc<[bool]>>,
    ticks: Ticks,
    theme: Arc<mondrian_ui_theme::Theme>,
}

impl Document {
    // Only local input is allowed to reuse an older bitmap during an
    // update. Never retain a previous projection across a selection change.
    fn same_viewport(&self, other: &Self) -> bool {
        self.visible == other.visible && self.same_content(other)
    }

    fn same_content(&self, other: &Self) -> bool {
        self.size == other.size
            && self.density == other.density
            && self.theme == other.theme
            && self.data == other.data
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Status {
    Loading,
    Ready,
    Scrolling,
    Filtering,
    Adjusting,
    Unavailable,
    Failed,
}

// Command slots are bounded at install. Each field keeps its identity during
// raster updates. Each submission button belongs to exactly one bitmap.
// Each command may edit scale, rotation and opacity once. Validate the
// total at install, and keep per-frame sampling allocation-free.
const MAX_FIELDS: usize = super::manifest::MAX_BUTTONS * 3;
type Ticks = Option<[u16; MAX_FIELDS]>;

enum Control {
    Submit(usize, Box<Button>),
    Field(usize),
    Guest(u32),
}

pub(super) struct Surface {
    id: WidgetId,
    panel: Uuid,
    projection: Projection,
    key: String,
    bounds: Rect,
    scroll: Scroll,
    search: Option<Box<Search>>,
    press: Option<([f32; 2], Uuid)>,
    click: Option<([[f32; 2]; 2], Uuid)>,
    status: Status,
    presented: Option<Uuid>,
    controls: Vec<Control>,
    fields: Vec<Field>,
    guest_controls: HashMap<u32, guest::Control>,
    guest_events: guest::Queue,
    text_changed: Rc<Cell<bool>>,
    displayed: Ticks,
    retry: Button,
    retry_requested: Rc<Cell<bool>>,
    loading: Label,
    failed: Label,
}
impl Surface {
    pub fn new(panel: Uuid, projection: Projection, l: &Localizer) -> Self {
        let retry_requested = Rc::new(Cell::new(false));
        let request = retry_requested.clone();
        let text_changed = Rc::new(Cell::new(false));
        let fields = (0..projection.input.fields.len())
            .map(|slot| Field::new(&projection.input, slot, &text_changed))
            .collect();
        Self {
            retry_requested,
            retry: Button::new(l.text("extension-web-retry"))
                .on_local_activate(move || request.set(true)),
            id: WidgetId::new(),
            panel,
            search: projection.command_search.then(|| Box::new(Search::new(l))),
            projection,
            key: format!("extension.web.{panel}"),
            bounds: Rect::ZERO,
            scroll: Scroll::default(),
            press: None,
            click: None,
            status: Status::Loading,
            presented: None,
            controls: Vec::new(),
            fields,
            guest_controls: HashMap::new(),
            guest_events: Default::default(),
            text_changed,
            displayed: None,
            loading: Label::new(l.text("extension-web-loading")),
            failed: Label::new(l.text("extension-web-unavailable")),
        }
    }
    // A frame and its focus order are one snapshot. A remounted widget may
    // reuse the bitmap but must bind new actions to its own surface identity.
    // A new time can change the invocation without changing any pixels.
    // Retire both queued pointer replies and keyboard identities before
    // allowing the same bitmap to bind fresh controls on the next poll.
    pub(super) fn refresh_cursor(&mut self, projection: Projection) {
        self.projection = projection;
        self.guest_controls.clear();
        self.guest_events.borrow_mut().clear();
        self.presented = None;
        self.press = None;
        self.click = None;
        self.status = Status::Loading;
    }

    fn present(&mut self, frame: &Frame, preserve_native: bool) -> Result<()> {
        // Rebind pending submissions locally after editing. The DOM and bitmap
        // contain no text and need no refresh.
        if !self.text_changed.replace(false) && self.presented == Some(frame.serial) {
            return Ok(());
        }
        let bounds = self.bounds;
        let mut controls = if preserve_native {
            std::mem::take(&mut self.controls)
                .into_iter()
                .filter(|c| !matches!(c, Control::Guest(_)))
                .collect()
        } else {
            Vec::with_capacity(frame.layout.buttons.len() + frame.layout.guest.len())
        };
        if !preserve_native {
            for transport::Placement(index, [l, t, r, b], input) in &frame.layout.buttons {
                let model = &self.projection.input;
                let owner = if *input {
                    model
                        .fields
                        .get(*index)
                        .ok_or_else(|| anyhow::anyhow!("unknown field"))?
                        .command
                } else {
                    *index
                };
                let command = model
                    .commands
                    .get(owner)
                    .ok_or_else(|| anyhow::anyhow!("invalid Web command index"))?;
                anyhow::ensure!(
                    self.search.as_ref().is_none_or(|search| search.includes(owner)),
                    "browser returned a filtered Web command"
                );
                let rect = Rect::new(
                    bounds.x + l * bounds.width,
                    bounds.y + t * bounds.height,
                    (r - l) * bounds.width,
                    (b - t) * bounds.height,
                );
                if *input {
                    let field = &mut self.fields[*index];
                    anyhow::ensure!(
                        !controls.iter().any(|c| matches!(c,Control::Field(i) if i==index)),
                        "duplicate field"
                    );
                    field.widget_mut().layout(rect);
                    controls.push(Control::Field(*index));
                } else {
                    let available = command.enabled
                        && model.text_field(owner).is_none_or(|slot| {
                            let visible = frame
                                .layout
                                .buttons
                                .iter()
                                .any(|transport::Placement(i, _, input)| *i == slot && *input);
                            visible
                                && matches!(&self.fields[slot],
                        Field::Text(t) if super::broker::valid_title_input(t.text()))
                        });
                    let mut control = Button::new(&command.title).enabled(available);
                    control.on_click = Some(dock::invoke(control.id().0, &command.id));
                    control.layout(rect);
                    controls.push(Control::Submit(*index, Box::new(control)));
                }
            }
        }
        anyhow::ensure!(
            self.projection.input.script.is_some() || frame.layout.guest.is_empty(),
            "guest controls require a dynamic panel"
        );
        self.sync_guest(&frame.layout.guest);
        controls.extend(frame.layout.guest.iter().map(|p| Control::Guest(p.id)));
        self.scroll.settle(
            frame.layout.top,
            frame.layout.limit,
            f64::from(frame.size[1]) / f64::from(bounds.height),
        );
        self.controls = controls;
        self.displayed = self.ticks();
        self.presented = Some(frame.serial);
        Ok(())
    }

    fn sync_guest(&mut self, placements: &[guest::Placement]) {
        let bounds = self.bounds;
        self.guest_controls.retain(|id, _| placements.iter().any(|p| p.id == *id));
        for p in placements {
            let [l, t, r, b] = p.bounds;
            let rect = Rect::new(
                bounds.x + l * bounds.width,
                bounds.y + t * bounds.height,
                (r - l) * bounds.width,
                (b - t) * bounds.height,
            );
            let queued = self.guest_events.borrow().pending(p.id);
            let control = self
                .guest_controls
                .entry(p.id)
                .or_insert_with(|| guest::Control::new(p, &self.guest_events));
            control.update(p, queued, &self.guest_events, rect);
        }
    }

    fn ticks(&self) -> Ticks {
        let mut ticks = None;
        for (i, field) in self.fields.iter().enumerate() {
            if let Field::Range(s) = field {
                ticks.get_or_insert([0; MAX_FIELDS])[i] = s.value().round() as u16;
            }
        }
        ticks
    }

    fn ready(&self) -> bool {
        matches!(self.status, Status::Ready | Status::Adjusting)
            && !self.search.as_ref().is_some_and(|s| s.pending())
    }

    fn can_submit(&self) -> bool {
        self.ready()
            && self.status == Status::Ready
            && !self.text_changed.get()
            && self.displayed == self.ticks()
            && !self.has_transient_interaction()
    }

    fn enabled_buttons<'a>(
        &'a self,
        command: &'a str,
    ) -> impl Iterator<Item = (usize, &'a Button)> {
        let active = self.can_submit();
        self.controls.iter().filter_map(move |control| {
            let Control::Submit(index, button) = control else {
                return None;
            };
            (active && button.is_enabled() && self.projection.input.commands[*index].id == command)
                .then_some((*index, button.as_ref()))
        })
    }

    pub(super) fn input_for(
        &self,
        sender: Uuid,
        command: &str,
    ) -> Option<Option<super::PanelInput>> {
        let (index, _) = self.enabled_buttons(command).find(|(_, b)| b.id().0 == sender)?;
        let model = &self.projection.input;
        let mut input = super::PanelInput::default();
        for (slot, binding) in model.fields.iter().enumerate() {
            if binding.command != index {
                continue;
            }
            match &self.fields[slot] {
                Field::Text(field) => input.title = Some(field.text().to_owned()),
                Field::Range(_) => input.ticks.push(self.displayed?[slot]),
            }
        }
        Some((input.title.is_some() || !input.ticks.is_empty()).then_some(input))
    }

    fn position(&self, p: Point) -> [f32; 2] {
        [
            (p.x - self.bounds.x) / self.bounds.width,
            (p.y - self.bounds.y) / self.bounds.height,
        ]
    }
    fn document(&mut self, density: f32, max_dimension: u32) -> Option<Document> {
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
        let visible = self.search.as_mut().and_then(|s| {
            if s.pending() {
                self.click = None;
                self.press = None;
                self.presented = None;
                self.scroll = Scroll::default();
            }
            s.visibility(&self.projection.input.commands)
        });
        Some(Document {
            ticks: self.ticks(),
            visible,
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
    fn layout(&mut self, mut bounds: Rect) {
        if let Some(search) = &mut self.search {
            let height = search.field.measure(LayoutConstraint::LOOSE).height.min(bounds.height);
            search.field.layout(Rect::new(bounds.x, bounds.y, bounds.width, height));
            bounds.y += height;
            bounds.height -= height;
        }
        if self.bounds != bounds {
            self.status = Status::Loading;
            self.presented = None;
            self.click = None;
            self.press = None;
        }
        self.bounds = bounds;
        self.loading.layout(bounds);
        let size = self.retry.measure(LayoutConstraint::LOOSE);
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
            && !self.has_transient_interaction()
            && !modifiers.shift
            && self.bounds.contains(*position)
            && self.scroll.advance(*delta)
        {
            if !self.scroll.pending() {
                return EventResult::Handled;
            }
            if self.press.take().is_some() {
                ctx.release_pointer_capture(self.id);
            }
            self.click = None;
            self.status = Status::Scrolling;
            ctx.request_repaint();
            return EventResult::Handled;
        }
        if !self.can_submit() {
            if matches!(event, UiEvent::MouseUp { button: MouseButton::Left, .. }) {
                self.press = None;
                ctx.release_pointer_capture(self.id);
            }
            return EventResult::Ignored;
        }
        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if self.bounds.contains(*position) =>
            {
                let Some(serial) = self.presented else {
                    return EventResult::Ignored;
                };
                self.press = Some((self.position(*position), serial));
                ctx.request_pointer_capture(self.id);
                EventResult::Handled
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. } => {
                ctx.release_pointer_capture(self.id);
                let Some((down, serial)) = self.press.take() else {
                    return EventResult::Ignored;
                };
                if self.bounds.contains(*position) && self.presented == Some(serial) {
                    self.click = Some(([down, self.position(*position)], serial));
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
        usize::from(self.search.is_some())
            + match self.status {
                _ if self.ready() => self.controls.len(),
                Status::Failed => 1,
                _ => 0,
            }
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        let index = match (&self.search, index) {
            (Some(search), 0) => return Some(&search.field),
            (Some(_), i) => i - 1,
            (None, i) => i,
        };
        match self.status {
            _ if self.ready() => match self.controls.get(index)? {
                Control::Submit(_, b) => Some(b.as_ref()),
                Control::Field(i) => Some(self.fields.get(*i)?.widget()),
                Control::Guest(id) => Some(self.guest_controls.get(id)?.widget()),
            },
            Status::Failed if index == 0 => Some(&self.retry),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        let ready = self.ready();
        let index = match (&mut self.search, index) {
            (Some(search), 0) => return Some(&mut search.field),
            (Some(_), i) => i - 1,
            (None, i) => i,
        };
        match self.status {
            _ if ready => match self.controls.get_mut(index)? {
                Control::Submit(_, b) => Some(b.as_mut()),
                Control::Field(i) => Some(self.fields.get_mut(*i)?.widget_mut()),
                Control::Guest(id) => Some(self.guest_controls.get_mut(id)?.widget_mut()),
            },
            Status::Failed if index == 0 => Some(&mut self.retry),
            _ => None,
        }
    }
    // Tab, keyboard activation and accessibility use the same Button as
    // native tools. Pointer presses still need DOM hit testing (CSS clipping,
    // overlap and transforms cannot be represented by native rectangles).
    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::MouseDown { position, .. }
                if self.ready()
                    && self.controls.iter().any(|c| match c {
                        Control::Field(i) => self.fields[*i].widget().hit_test(*position),
                        Control::Guest(id) => self.guest_controls.get(id).is_some_and(|c| {
                            c.owns_pointer()
                                && (c.widget().hit_test(*position)
                                    || c.widget().overlay_hit_test(*position))
                        }),
                        _ => false,
                    }) =>
            {
                EventResult::Ignored
            }
            UiEvent::MouseDown { .. } | UiEvent::MouseUp { .. } => self.event(event, ctx),
            _ => EventResult::Ignored,
        }
    }
    fn has_transient_interaction(&self) -> bool {
        self.fields.iter().any(|f| {
            f.widget().has_active_pointer_interaction()
                || matches!(f,Field::Text(t) if t.is_composing())
        }) || self.guest_controls.values().any(guest::Control::transient)
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point) || self.search.as_ref().is_some_and(|s| s.field.hit_test(point))
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn paint(&self, ctx: &mut PaintContext) {
        if let Some(search) = &self.search {
            search.field.paint(ctx);
        }
        ctx.push_clip(self.bounds);
        match self.status {
            Status::Ready | Status::Scrolling | Status::Filtering | Status::Adjusting => {
                ctx.encoder.draw_external_texture(
                    &self.key,
                    self.bounds,
                    Rect::new(0., 0., 1., 1.),
                    mondrian_core::Color::WHITE,
                );
                if self.ready() {
                    for control in &self.controls {
                        match control {
                            // Only the host knows whether the draft is valid.
                            Control::Submit(i, button)
                                if self.projection.input.text_field(*i).is_some() =>
                            {
                                button.paint(ctx)
                            }
                            Control::Submit(_, button) => button.paint_focus_indicator(ctx),
                            Control::Field(i) => self.fields[*i].paint(ctx),
                            Control::Guest(id) => self.guest_controls[id].paint(ctx),
                        }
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
    changes: Option<(Uuid, std::ops::Range<u32>)>,
}

impl Frame {
    // The pipe thread compares complete rows. Keep a single contiguous
    // band so a change never creates more than one queue write.
    fn changed_rows(&self, pixels: &[u8]) -> std::ops::Range<u32> {
        let stride = self.size[0] as usize * 4;
        let mut rows =
            self.pixels.chunks_exact(stride).zip(pixels.chunks_exact(stride)).enumerate();
        let Some((first, _)) = rows.find(|(_, (a, b))| a != b) else {
            return 0..0;
        };
        let last = rows.rfind(|(_, (a, b))| a != b).map_or(first, |(row, _)| row);
        first as u32..(last + 1) as u32
    }

    // A skipped frame, remount or recreated device needs a complete image.
    pub(in crate::app_ui) fn upload_rows(&self, resident: Option<Uuid>) -> std::ops::Range<u32> {
        match &self.changes {
            Some((base, rows)) if Some(*base) == resident => rows.clone(),
            _ => 0..self.size[1],
        }
    }
}

enum Pending {
    Render(Document),
    Probe(Document, bool),
    GuestInput,
    Click {
        sender: Option<WidgetId>,
        points: [[f32; 2]; 2],
    },
}

#[derive(Default)]
struct Session {
    worker: Option<Worker>,
    pending: Option<(Pending, Instant)>,
    shown: Option<Document>,
    frame: Option<Arc<Frame>>,
    next_probe: Option<Instant>,
    force_probe: bool,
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
        if view.text_changed.get() {
            view.press = None;
            view.click = None;
        }
        if !interactive && view.scroll.pending() {
            view.scroll = Scroll::default();
            view.presented = None;
        }
        let retry = view.retry_requested.replace(false);
        if self.failed {
            if !interactive || !retry {
                return Ok(Status::Failed);
            }
            *self = Self::default();
        }
        if self.worker.is_none() {
            self.worker = supervisors.start(view.projection.provider.clone())?;
            if self.worker.is_none() {
                poll.pending = true;
                return Ok(Status::Loading);
            }
        }
        // Check the deadline before consuming a late reply, including when
        // the UI itself was paused until after the request expired.
        if self.pending.as_ref().is_some_and(|(_, start)| {
            let timeout = if doc.data.script.is_some() && self.shown.is_some() {
                Duration::from_secs(3)
            } else {
                transport::REQUEST_TIMEOUT
            };
            start.elapsed() >= timeout
        }) {
            if let Some(worker) = &self.worker {
                worker.interrupt();
            }
            anyhow::bail!("Web panel deadline");
        }
        if let Some((Pending::Click { sender, .. }, _)) = &mut self.pending
            && (!interactive
                || !view.can_submit()
                || view.presented.is_none()
                || self.shown.as_ref() != Some(&doc))
        {
            *sender = None;
        }
        let mut preserve_native = false;
        if let Some(worker) = &self.worker
            && let Some(transport::Reply { data: bytes, layout, changes }) = worker.poll()?
        {
            let (pending, _) =
                self.pending.take().ok_or_else(|| anyhow::anyhow!("unsolicited Web reply"))?;
            match pending {
                Pending::Render(rendered) if rendered.same_content(&doc) => {
                    self.frame = Some(Arc::new(Frame {
                        key: view.key.clone(),
                        serial: Uuid::new_v4(),
                        size: doc.size,
                        pixels: bytes,
                        layout,
                        changes,
                    }));
                    self.shown = Some(rendered);
                    if doc.data.script.is_some() {
                        self.next_probe = Some(Instant::now() + Duration::from_millis(100));
                    }
                    poll.repaint = true;
                }
                Pending::Probe(rendered, force) => {
                    let mut changed = false;
                    if !bytes.is_empty() && rendered == doc {
                        let previous = self.frame.as_ref().expect("probed document has a frame");
                        changed = previous.layout != layout
                            || changes.as_ref().is_none_or(|(_, rows)| !rows.is_empty());
                        if (changed || force) && view.has_transient_interaction() {
                            // A dynamic redraw must not move a captured native field.
                            // The renderer consumed its dirty bit, so request a fresh frame.
                            self.force_probe = true;
                        } else if changed {
                            let serial = Uuid::new_v4();
                            preserve_native = previous.layout.buttons == layout.buttons
                                && view.presented == Some(previous.serial)
                                && !view.text_changed.get();
                            if previous.layout == layout
                                && view.presented == Some(previous.serial)
                                && !view.text_changed.get()
                            {
                                // A visual-only guest refresh leaves native command identities,
                                // focus, and drafts intact.
                                view.presented = Some(serial);
                            }
                            self.frame = Some(Arc::new(Frame {
                                key: view.key.clone(),
                                serial,
                                size: doc.size,
                                pixels: bytes,
                                layout,
                                changes,
                            }));
                            poll.repaint = true;
                        } else if force {
                            // The DOM may reject or normalize a native edit
                            // without changing its bitmap or layout. Restore
                            // that authoritative value without a texture write.
                            view.sync_guest(&layout.guest);
                            poll.repaint = true;
                        }
                    }
                    self.next_probe = Some(
                        Instant::now() + Duration::from_millis(if changed { 33 } else { 100 }),
                    );
                }
                Pending::GuestInput => {
                    self.next_probe = Some(Instant::now());
                    self.force_probe = true;
                }
                Pending::Click { sender: Some(sender), points }
                    if sender == view.id && !bytes.is_empty() && interactive =>
                {
                    let command = std::str::from_utf8(&bytes)?;
                    // A renderer may select a DOM control only within its
                    // published layout, after an actual host pointer gesture.
                    anyhow::ensure!(
                        self.frame.as_ref().is_some_and(|frame| {
                            frame.layout.buttons.iter().any(
                                |transport::Placement(index, [l, t, r, b], input)| {
                                    !input
                                        && view
                                            .projection
                                            .input
                                            .commands
                                            .get(*index)
                                            .is_some_and(|c| c.id == command)
                                        && points.iter().all(|[x, y]| {
                                            (*l..=*r).contains(x) && (*t..=*b).contains(y)
                                        })
                                },
                            )
                        }),
                        "Web click outside the declared control"
                    );
                    if let Some(action) =
                        view.enabled_buttons(command).find_map(|(_, b)| b.on_click.clone())
                    {
                        poll.actions.push(action);
                    } else {
                        // The DOM knows the command grant, but cannot see an
                        // empty, invalid or hidden native draft.
                        anyhow::ensure!(
                            view.controls.iter().any(|c| matches!(c,
                            Control::Submit(i,b) if !b.is_enabled()
                                && view.projection.input.text_field(*i).is_some()
                                && view.projection.input.commands[*i].id==command)),
                            "unavailable Web control"
                        );
                    }
                }
                _ => {}
            }
        }
        if self.pending.is_none() && self.shown.as_ref() != Some(&doc) {
            if !self.shown.as_ref().is_some_and(|shown| shown.same_content(&doc)) {
                self.shown = None;
                self.frame = None;
            }
            let request = Request::Render {
                previous: self.frame.clone(),
                size: doc.size,
                input: doc.data.clone(),
                visible: doc.visible.clone(),
                ticks: doc.ticks,
                style: source::style(&doc.theme, doc.density),
            };
            self.submit(request, Pending::Render(doc.clone()))?;
        } else if self.pending.is_none() {
            let guest = if interactive && doc.data.script.is_some() {
                view.guest_events.borrow_mut().take()?
            } else {
                view.guest_events.borrow_mut().clear();
                None
            };
            if let Some(event) = guest {
                if self
                    .frame
                    .as_ref()
                    .is_some_and(|f| f.layout.guest.iter().any(|p| p.accepts(&event)))
                {
                    self.submit(Request::GuestInput(event), Pending::GuestInput)?;
                }
            } else if interactive && let Some(top) = view.scroll.take() {
                self.submit(
                    Request::Scroll { size: doc.size, top },
                    Pending::Render(doc.clone()),
                )?;
            } else if let Some((points, serial)) = view.click.take() {
                if interactive && self.frame.as_ref().is_some_and(|f| f.serial == serial) {
                    self.submit(
                        Request::Click(points),
                        Pending::Click { sender: Some(view.id), points },
                    )?;
                    if doc.data.script.is_some() {
                        self.next_probe = Some(Instant::now());
                    }
                }
            } else if let Some(deadline) = self.next_probe
                && view.press.is_none()
                && !view.has_transient_interaction()
            {
                if deadline <= Instant::now() {
                    let previous = self.frame.clone().expect("probed document has a frame");
                    let force = std::mem::take(&mut self.force_probe);
                    self.submit(
                        Request::Probe { previous, force },
                        Pending::Probe(doc.clone(), force),
                    )?;
                } else {
                    poll.wake = Some(poll.wake.map_or(deadline, |current| current.min(deadline)));
                }
            }
        }
        poll.pending |= self.pending.is_some();
        // Keep routing the same slider while the worker catches up. A
        // superseded render may still be in flight after a drag is cancelled.
        if view.presented.is_some()
            && !view.scroll.pending()
            && let Some((Pending::Render(r), _)) = &self.pending
            && let Some(shown) = &self.shown
            && r.ticks != shown.ticks
            && r.same_viewport(&doc)
            && shown.same_viewport(&doc)
        {
            return Ok(Status::Adjusting);
        }
        Ok(if self.shown.as_ref() == Some(&doc) {
            // A scroll keeps the last bitmap until its replacement arrives.
            // Never expose stale button identities while the viewport moves.
            if view.scroll.pending() || matches!(self.pending, Some((Pending::Render(_), _))) {
                return Ok(Status::Scrolling);
            }
            view.present(
                self.frame.as_ref().expect("shown document has a frame"),
                preserve_native,
            )?;
            Status::Ready
        } else if self.shown.as_ref().is_some_and(|shown| shown.same_content(&doc)) {
            Status::Filtering
        } else {
            Status::Loading
        })
    }
}

pub(in crate::app_ui) struct Panels {
    max_dimension: u32,
    live: HashMap<(Uuid, Uuid, Option<super::AuthoringSessionId>), Session>,
    supervisors: transport::Supervisors,
}

#[derive(Default)]
pub(in crate::app_ui) struct Poll {
    pub actions: Vec<Action>,
    pub repaint: bool,
    pub pending: bool,
    pub wake: Option<Instant>,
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

// Transfer only committed field contents between matching live mounts in
// one synchronous rebuild. New widgets keep their own IDs, callbacks and
// empty focus, undo, IME and pending-click state. Nothing survives unmount.
pub(in crate::app_ui) fn restore_form_values(previous: &mut dyn Widget, next: &mut dyn Widget) {
    visit(previous, &mut |old| {
        if old.fields.is_empty() {
            return;
        }
        visit(next, &mut |new| {
            if old.panel == new.panel && old.projection == new.projection {
                for (field, previous) in new.fields.iter_mut().zip(&old.fields) {
                    field.restore_value(previous);
                }
            }
        });
    });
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
        let activation = super::current().unwrap().token;
        let (_, session) = self
            .live
            .iter()
            .find(|((id, token, _), _)| *id == panel && *token == activation)
            .unwrap();
        session.worker.as_ref().unwrap().interrupt();
    }

    pub(super) fn shutdown(&mut self) -> bool {
        self.clear();
        self.supervisors.drain()
    }

    pub fn frames(&self) -> impl Iterator<Item = &Frame> {
        self.live.values().filter_map(|s| s.frame.as_deref())
    }
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }
    pub fn clear(&mut self) {
        self.live.clear();
    }
    pub fn poll<'a>(
        &mut self,
        roots: impl IntoIterator<Item = &'a mut dyn Widget>,
        density: f32,
        interactive: bool,
    ) -> Poll {
        let mut result = Poll::default();
        let mut mounted = Vec::new();
        let token = super::current().map(|s| s.token);
        let mut update = |view: &mut Surface| {
            let key = (
                view.panel,
                view.projection.activation,
                view.projection.project,
            );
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
            if !matches!(
                status,
                Status::Ready | Status::Scrolling | Status::Adjusting
            ) {
                view.scroll = Scroll::default();
            }
            if !matches!(status, Status::Ready | Status::Adjusting) {
                view.presented = None;
                // Preserve drafts but retire focus and capture with removed controls.
                view.guest_controls.clear();
                for control in view.controls.drain(..) {
                    if let Control::Field(i) = control
                        && let Some(field) = view.fields.get_mut(i)
                    {
                        field.retire(&view.projection.input, i, &view.text_changed);
                    }
                }
            }
            if !interactive
                || matches!(
                    status,
                    Status::Failed | Status::Unavailable | Status::Loading | Status::Filtering
                )
            {
                view.guest_events.borrow_mut().clear();
            }
            if !interactive || status != Status::Ready {
                view.press = None;
                view.click = None;
            }
            if status != view.status {
                view.status = status;
                result.repaint = true;
            }
        };
        // Reconcile once across both mounts. Moving a tab must not tear down
        // its process or create an extra per-window browser allowance.
        for root in roots {
            visit(root, &mut update);
        }
        self.live.retain(|key, _| mounted.contains(key));
        result
    }
}

#[test]
fn native_controls_leave_space_for_the_document_and_failure_message() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let loc = Localizer::new(super::AppUiLocale::EnUs).unwrap();
    let projection = Projection {
        activation: Uuid::new_v4(),
        project: None,
        provider: {
            let mut snapshot =
                super::Snapshot::compile(super::manifest::Inventory::default()).unwrap();
            snapshot.source = super::storage::Source::of(Some(b"layout fixture"));
            snapshot.publication_path = Some(std::path::PathBuf::from("layout fixture"));
            super::provider::WebProvider::Official {
                publication: super::provider::Publication::from_snapshot(&snapshot).unwrap(),
                release: None,
            }
        },
        command_search: true,
        input: Arc::new(source::Input {
            script: None,
            locale: loc.locale().language_tag().to_owned(),
            commands: vec![],
            fields: vec![],
            selection: String::new(),
            nodes: markup::Markup::try_from("<main></main>".to_owned()).unwrap().nodes,
            css: String::new(),
        }),
    };
    let mut view = Surface::new(Uuid::new_v4(), projection, &loc);
    let search = &view.search.as_ref().unwrap().field;
    let search_height = search.measure(LayoutConstraint::LOOSE).height;
    let retry_height = view.retry.measure(LayoutConstraint::LOOSE).height;
    let bounds = Rect::new(10., 50., 320., (search_height + retry_height) * 3.);
    view.layout(bounds);
    let field = view.child(0).unwrap().accessibility_bounds().unwrap();
    assert_eq!(field.height, search_height);
    assert_eq!(field.y + field.height, view.bounds.y);
    assert!(view.document(1., 4096).is_some());
    view.status = Status::Failed;
    let retry = view.child(1).unwrap().accessibility_bounds().unwrap();
    assert_eq!(retry.height, retry_height);
    assert!(retry.y > view.bounds.y);
    assert!(((retry.y + retry.height) - (bounds.y + bounds.height)).abs() < 0.01);
    // A compressed dock must recover on expansion without a remount.
    view.layout(Rect::new(bounds.x, bounds.y, bounds.width, search_height));
    assert!(view.document(1., 4096).is_none());
    view.layout(bounds);
    assert!(view.document(1., 4096).is_some());
}

#[test]
fn panel_upload_requires_the_exact_base_including_after_skips() {
    let mut frame = Frame {
        key: String::new(),
        serial: Uuid::new_v4(),
        size: [3, 5],
        pixels: vec![0; 3 * 5 * 4],
        layout: Default::default(),
        changes: None,
    };
    let base = frame.serial;
    let stride = frame.size[0] as usize * 4;
    assert_eq!(frame.upload_rows(Some(base)), 0..5);
    assert_eq!(frame.changed_rows(&frame.pixels), 0..0);
    for first in 0..5 {
        for last in first..5 {
            let mut pixels = frame.pixels.clone();
            pixels[first * stride] = 1;
            pixels[(last + 1) * stride - 1] = 2;
            let rows = frame.changed_rows(&pixels);
            assert_eq!(rows, first as u32..last as u32 + 1);
            frame.changes = Some((base, rows.clone()));
            assert_eq!(frame.upload_rows(Some(base)), rows);
            assert_eq!(frame.upload_rows(Some(Uuid::new_v4())), 0..5);
            assert_eq!(frame.upload_rows(None), 0..5);
        }
    }
}
