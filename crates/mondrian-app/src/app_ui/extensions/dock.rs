//! Extension tabs use the normal persisted dock tree. The layout only stores
//! identity. Titles, actions and availability come from the current snapshot.
use super::{
    available,
    manifest::{Package, Window},
    Action, AppState, AppUiLocale, Localizer, Snapshot, Uuid,
};
use anyhow::{ensure, Context, Result};
use mondrian_editor_state::state::PanelKind;
use mondrian_ui_core::Widget;
use mondrian_ui_widgets::{Button, DockPanel, FlexChild, FlexContainer, Label, ScrollView};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(super) fn panel_id(package: &str, window: &str) -> Uuid {
    let digest = blake3::hash(format!("mondrian.workbench.panel.v1/{package}#{window}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest.as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

pub(super) type Row = (String, Action, bool);

pub(super) fn buttons(
    snapshot: &Snapshot,
    p: &Package,
    w: &Window,
    state: &AppState,
    locale: AppUiLocale,
    ticket: Option<Uuid>,
) -> Vec<Row> {
    w.buttons
        .iter()
        .map(|id| button(snapshot, p, id, state, locale, ticket))
        .collect()
}

pub(super) fn button(
    snapshot: &Snapshot,
    p: &Package,
    id: &str,
    state: &AppState,
    locale: AppUiLocale,
    ticket: Option<Uuid>,
) -> Row {
    let command = p.commands.iter().find(|c| c.id == id).expect("validated command");
    let full = format!("{}#{id}", p.id);
    let enabled = available(snapshot, &full, state);
    (
        snapshot.label(locale, &full, &command.title),
        snapshot.action(state, full, ticket),
        enabled,
    )
}

#[derive(Debug)]
struct View {
    title: String,
    owner: String,
    window: String,
    frame: i64,
    content: super::layout::Content,
    web: Option<super::web::Projection>,
}

impl View {
    fn project(
        snapshot: &Snapshot,
        owner: &super::manifest::Installed,
        w: &Window,
        state: &AppState,
        l: &Localizer,
    ) -> Option<Self> {
        let p = &owner.package;
        let key = format!("{}#{}", p.id, w.id);
        let content = super::layout::project(snapshot, p, w, state, l);
        let web = match &w.web {
            Some(source) => {
                if source.has_script()
                    && !owner.may_access(state, super::manifest::Permission::Compute)
                {
                    return None;
                }
                Some(source.project(
                    state,
                    l,
                    &content,
                    owner,
                    snapshot.token,
                    snapshot.web_provider(p, w)?,
                ))
            }
            None => None,
        };
        Some(Self {
            title: snapshot.label(l.locale(), &key, &w.title),
            owner: p.id.clone(),
            window: w.id.clone(),
            frame: state.current_frame(),
            content,
            web,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::app_ui) struct DockViews {
    entries: Arc<HashMap<Uuid, Arc<View>>>,
    activation: Option<Uuid>,
    frame: i64,
    missing: String,
    // Drafts belong to the ordered edit targets, even if two selections
    // would display identical readouts. The shell checks session and sequence.
    form_scope: Option<(u64, Arc<[crate::app::SelectedClipRef]>)>,
    // Local to the live model, never shared with its tab factories. A successful
    // extension dispatch requests a fresh model before the next UI turn.
    submitted: HashSet<Uuid>,
}
impl DockViews {
    pub(in crate::app_ui) fn project(state: &AppState, localizer: &Localizer) -> Self {
        let snapshot = super::current();
        let mut entries = HashMap::new();
        if let Some(snapshot) = &snapshot {
            for owner in snapshot.inventory.packages.iter().filter(|i| i.enabled) {
                for w in owner
                    .package
                    .windows
                    .iter()
                    .filter(|w| snapshot.window_available(&owner.package, w) && w.dock)
                {
                    if let Some(view) = View::project(snapshot, owner, w, state, localizer) {
                        entries.insert(panel_id(&owner.package.id, &w.id), Arc::new(view));
                    }
                }
            }
        }
        Self {
            form_scope: (state.selected_clips().len() <= super::query::MAX_ROWS
                && entries
                    .values()
                    .any(|v| v.web.as_ref().is_some_and(super::web::Projection::has_fields)))
            .then(|| {
                (
                    state.project_author_generation(),
                    Arc::from(state.selected_clips()),
                )
            }),
            activation: snapshot.map(|s| s.token),
            frame: state.current_frame(),
            entries: Arc::new(entries),
            missing: localizer.text("extension-missing"),
            submitted: HashSet::new(),
        }
    }

    pub(in crate::app_ui) fn same_form_scope(&self, next: &Self) -> bool {
        self.form_scope.is_some()
            && self.form_scope == next.form_scope
            && self.activation == next.activation
    }

    pub(in crate::app_ui) fn title(&self, id: Uuid) -> &str {
        self.entries.get(&id).map_or(&self.missing, |v| &v.title)
    }

    pub(in crate::app_ui) fn has_web(&self) -> bool {
        self.entries.values().any(|v| v.web.is_some())
    }

    pub(in crate::app_ui) fn widget(&self, id: Uuid, locale: AppUiLocale) -> Box<dyn Widget> {
        Self::build(
            id,
            self.entries.get(&id).map(Arc::as_ref),
            locale,
            &self.missing,
        )
    }

    fn build(
        id: Uuid,
        view: Option<&View>,
        locale: AppUiLocale,
        fallback: &str,
    ) -> Box<dyn Widget> {
        let Ok(l) = Localizer::new(locale) else {
            return Box::new(Label::new(fallback.to_owned()));
        };
        if let Some(web) = view.and_then(|v| v.web.as_ref()) {
            return Box::new(super::web::Surface::new(id, web.clone(), &l));
        }
        Box::new(Self::native(id, view, &l))
    }

    fn native(id: Uuid, view: Option<&View>, l: &Localizer) -> ScrollView {
        let mut scroll = ScrollView::new(None);
        let mut rows = Vec::new();
        if let Some(view) = view {
            rows.push(FlexChild::fixed(Box::new(
                Label::new(view.owner.clone()).muted(),
            )));
            rows.push(FlexChild::fixed(view.content.widget(scroll.id().0)));
        } else {
            rows.push(FlexChild::fixed(Box::new(Label::new(
                l.text("extension-missing"),
            ))));
        }
        rows.push(FlexChild::fixed(Box::new(
            Button::new(l.text("extension-close-panel"))
                .on_click(Action::TogglePanel(PanelKind::Extension(id))),
        )));
        scroll.replace_child(Box::new(FlexContainer::column(rows).with_gap(6.0)));
        scroll
    }

    // Refresh open tabs at a settled cursor. Playback and renderer wakes
    // must not reproject every installed package, nor rebuild the workbench.
    pub(in crate::app_ui) fn refresh_cursor<'a>(
        &mut self,
        roots: impl IntoIterator<Item = &'a mut dyn Widget>,
        state: &AppState,
        localizer: &Localizer,
        layout_changed: bool,
    ) {
        if self.entries.is_empty() || state.is_playing() {
            return;
        }
        let frame = state.current_frame();
        if !layout_changed && self.frame == frame {
            return;
        }
        let Some(snapshot) = super::current().filter(|s| Some(s.token) == self.activation) else {
            return;
        };
        self.frame = frame;
        for root in roots {
            self.refresh_tabs(root, state, localizer, &snapshot);
        }
    }

    fn refresh_tabs(
        &mut self,
        widget: &mut dyn Widget,
        state: &AppState,
        l: &Localizer,
        snapshot: &Snapshot,
    ) {
        let Some(panel) = widget.as_any_mut().and_then(|a| a.downcast_mut::<DockPanel>()) else {
            for index in 0..widget.child_count() {
                if let Some(child) = widget.child_mut(index) {
                    self.refresh_tabs(child, state, l, snapshot);
                }
            }
            return;
        };
        for kind in panel.tab_kinds() {
            let PanelKind::Extension(id) = kind else {
                continue;
            };
            let Some(view) = self.entries.get(&id) else {
                continue;
            };
            if view.frame == self.frame {
                continue;
            }
            let Some(owner) = snapshot.active_package(&view.owner) else {
                continue;
            };
            let Some(window) = owner
                .package
                .windows
                .iter()
                .find(|w| snapshot.window_available(&owner.package, w) && w.id == view.window)
            else {
                continue;
            };
            let Some(next) = View::project(snapshot, owner, window, state, l) else {
                continue;
            };
            let changed = next.content != view.content || next.web != view.web;
            let next = Arc::new(next);
            Arc::make_mut(&mut self.entries).insert(id, next.clone());
            if !changed {
                continue;
            }
            let locale = l.locale();
            panel.set_tab_content_factory(kind, move || {
                Self::build(id, Some(&next), locale, &next.title)
            });
            if panel.active_panel_kind() != kind {
                continue;
            }
            let Some(root) = panel
                .child_mut(1)
                .and_then(|slot| slot.child_mut(0))
                .and_then(|child| child.as_any_mut())
            else {
                continue;
            };
            let view = &self.entries[&id];
            if let Some(web) = &view.web {
                if let Some(surface) = root.downcast_mut::<super::web::Surface>() {
                    surface.refresh_cursor(web.clone());
                }
            } else if let Some(scroll) = root.downcast_mut::<ScrollView>() {
                let saved = scroll.state();
                *scroll = Self::native(id, Some(view), l);
                scroll.restore_state(&saved);
            }
        }
    }
}

// Only the message is supplied by panel content. The mount is stamped by
// its host. It is distinct from the stable, persisted panel identity.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PanelMessage {
    api: u32,
    command: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    surface: Uuid,
    message: PanelMessage,
}

pub(super) fn invoke(surface: Uuid, command: &str) -> Action {
    Action::Custom {
        namespace: super::NAMESPACE.into(),
        name: "panel".into(),
        payload: serde_json::json!(Envelope {
            surface,
            message: PanelMessage { api: 1, command: command.to_owned() }
        }),
    }
}

// An event may outlive the presented control. Reject it during resolution
// without treating it as a failed invocation of a live command.
#[derive(Debug, thiserror::Error)]
#[error("panel control is no longer active")]
pub(in crate::app_ui) struct InactivePanelControl;

// Each tab switch or reconstruction installs a fresh root under PanelSlot.
// Stop at slots so a sender can never be mistaken for another panel's child.
fn mounted_panel(
    widget: &dyn Widget,
    surface: Uuid,
    command: &str,
) -> Option<(Uuid, Option<super::PanelInput>)> {
    if let Some(kind) = widget.panel_kind() {
        let PanelKind::Extension(id) = kind else {
            return None;
        };
        let root = widget.child(0)?;
        if let Some(web) = root.as_any().and_then(|a| a.downcast_ref::<super::web::Surface>()) {
            return web.input_for(surface, command).map(|input| (id, input));
        }
        return (root.id().0 == surface).then_some((id, None));
    }
    (0..widget.child_count())
        .find_map(|index| mounted_panel(widget.child(index)?, surface, command))
}

impl DockViews {
    pub(in crate::app_ui) fn resolve<'a>(
        &mut self,
        roots: impl IntoIterator<Item = &'a dyn Widget>,
        action: &Action,
        state: &AppState,
        locale: AppUiLocale,
        dialog: Option<Uuid>,
    ) -> Result<Option<super::Request>> {
        let Action::Custom { namespace, name, payload } = action else {
            return Ok(None);
        };
        if namespace != super::NAMESPACE || name != "panel" {
            return super::resolve(action, state, locale, dialog);
        }
        ensure!(dialog.is_none(), "panel is not interactive");
        let Envelope { surface, message } = serde_json::from_value(payload.clone())?;
        ensure!(message.api == 1, "unsupported panel message");
        let (id, input) = roots
            .into_iter()
            .find_map(|root| mounted_panel(root, surface, &message.command))
            .ok_or(InactivePanelControl)?;
        ensure!(!self.submitted.contains(&id), "panel already submitted");
        let action = self
            .entries
            .get(&id)
            .and_then(|view| view.content.enabled_action(&message.command))
            .context("unavailable panel command")?;
        let request = super::resolve_with_input(action, state, locale, None, input)?;
        if request.is_some() {
            self.submitted.insert(id);
        }
        Ok(request)
    }
}
