//! Data-only workbench packages. No script, DLL, resource path or raw Action payload.
use super::language::{Language, Tag};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Package {
    pub id: String,
    pub api: u32,
    pub revision: u32,
    #[serde(default)]
    requires: Vec<Dependency>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub windows: Vec<Window>,
    #[serde(default)]
    pub languages: Vec<Language>,
    #[serde(default)]
    translations: Vec<Translation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    id: String,
    minimum: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Builtin(String),
    Seek { offset_frames: i32 },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub id: String,
    pub title: String,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub menus: Vec<Slot>,
    #[serde(default)]
    pub when: When,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Window {
    pub id: String,
    pub title: String,
    pub buttons: Vec<String>,
    pub menus: Vec<Slot>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::app_ui) enum Slot {
    Edit,
    View,
    Window,
    Assets,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum When {
    #[default]
    Workspace,
    Sequence,
    Selection,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Translation {
    target: String,
    locale: Tag,
    labels: Vec<Label>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Label {
    pub key: String,
    pub text: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installed {
    pub package: Package,
    pub enabled: bool,
    pub allow_edit: bool,
    pub allow_language: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    pub packages: Vec<Installed>,
}

fn segment(s: &str) -> bool {
    (1..=48).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && !s.ends_with('-')
        && s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(super) fn valid_text(s: &str, max: usize) -> bool {
    !s.trim().is_empty()
        && s.len() <= max
        && !s.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

// This is a public allowlist, never a lookup of arbitrary internal command names.
// Only view operations may precede a terminal command. An invocation cannot
// leave half a series of authoring edits behind.
fn validate_steps(command: &Command, allow_edit: bool, builtins: &super::Builtins) -> Result<()> {
    ensure!((1..=8).contains(&command.steps.len()), "expected 1–8 steps");
    for (i, step) in command.steps.iter().enumerate() {
        let id = match step {
            Step::Builtin(id) => id,
            Step::Seek { offset_frames } => {
                ensure!(
                    i + 1 == command.steps.len() && *offset_frames != 0,
                    "frame offset must be nonzero and final"
                );
                continue;
            }
        };
        let descriptor = builtins.get(id.as_str()).context("unknown command")?;
        use mondrian_editor_state::Action;
        if matches!(
            descriptor.action(),
            Action::FocusPanel(_) | Action::SwitchWorkspace(_)
        ) {
            continue;
        }
        ensure!(
            i + 1 == command.steps.len(),
            "only workspace and focus commands can precede the last step"
        );
        match id.as_str() {
            "transport.shuttle_stop"
            | "transport.shuttle_reverse"
            | "transport.shuttle_forward"
            | "transport.go_to_start"
            | "transport.go_to_end"
            | "transport.step_back"
            | "transport.step_forward"
            | "edit.select_all"
            | "edit.deselect_all" => {}
            "timeline.split_at_playhead"
            | "timeline.mark_in"
            | "timeline.mark_out"
            | "edit.duplicate"
            | "edit.delete_selection"
            | "edit.ripple_delete_selection" => {
                ensure!(allow_edit, "{id} requires explicit --allow-edit")
            }
            _ => anyhow::bail!("unavailable extension command {id}"),
        }
    }
    Ok(())
}

impl Package {
    fn has_key(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c.id == name) || self.windows.iter().any(|w| w.id == name)
    }

    fn validate(&self, owner: &Installed, builtins: &super::Builtins) -> Result<()> {
        ensure!(
            self.api == 1 && self.revision > 0,
            "unsupported api or revision"
        );
        ensure!(
            self.id.len() <= 128
                && self.id.contains('.')
                && self.id.split('.').all(segment)
                && !self.id.starts_with("mondrian."),
            "invalid or reserved package id"
        );
        ensure!(
            self.commands.len() <= 64 && self.windows.len() <= 16 && self.requires.len() <= 32,
            "too many contributions"
        );
        ensure!(
            !self.commands.is_empty()
                || !self.languages.is_empty()
                || !self.translations.is_empty(),
            "empty package"
        );
        ensure!(
            owner.allow_language || self.languages.is_empty(),
            "UI language requires explicit --allow-language"
        );
        let mut keys = BTreeSet::new();
        for (id, title, menus) in self
            .commands
            .iter()
            .map(|v| (&v.id, &v.title, &v.menus))
            .chain(self.windows.iter().map(|v| (&v.id, &v.title, &v.menus)))
        {
            ensure!(
                segment(id) && keys.insert(id) && valid_text(title, 192),
                "invalid or duplicate contribution {id}"
            );
            ensure!(
                menus.iter().collect::<BTreeSet<_>>().len() == menus.len(),
                "duplicate menu on {id}"
            );
        }
        for c in &self.commands {
            validate_steps(c, owner.allow_edit, builtins)
                .with_context(|| format!("invalid command {}", c.id))?;
        }
        for w in &self.windows {
            ensure!(
                !w.menus.is_empty() && (1..=8).contains(&w.buttons.len()),
                "invalid window {}",
                w.id
            );
            ensure!(
                w.buttons.iter().all(|id| self.commands.iter().any(|c| &c.id == id)),
                "unknown button command"
            );
        }
        Ok(())
    }
}

pub(super) type Labels = BTreeMap<String, BTreeMap<String, String>>;

impl Inventory {
    // Validate even disabled packages, but only active dependencies must be enabled.
    // Removal and upgrades cannot silently strand an installed translation provider.
    pub fn validate(&self, builtins: &super::Builtins) -> Result<Labels> {
        ensure!(self.packages.len() <= 128, "too many installed packages");
        let mut all = BTreeMap::new();
        for item in &self.packages {
            let p = &item.package;
            p.validate(item, builtins).with_context(|| format!("package {}", p.id))?;
            ensure!(
                all.insert(&p.id, item).is_none(),
                "duplicate package {}",
                p.id
            );
        }
        let visible: usize = self
            .packages
            .iter()
            .filter(|i| i.enabled)
            .map(|i| i.package.commands.len() + i.package.windows.len())
            .sum();
        ensure!(visible <= 512, "too many active workbench contributions");
        let mut labels = Labels::new();
        let mut ready = BTreeSet::new();
        while ready.len() < all.len() {
            let before = ready.len();
            for (id, item) in &all {
                let p = &item.package;
                if ready.contains(*id) {
                    continue;
                }
                let mut deps = BTreeSet::new();
                for d in &p.requires {
                    ensure!(
                        deps.insert(&d.id) && d.minimum > 0,
                        "invalid dependency in {id}"
                    );
                    let dep =
                        all.get(&d.id).with_context(|| format!("missing dependency {}", d.id))?;
                    ensure!(
                        dep.package.revision >= d.minimum && (!item.enabled || dep.enabled),
                        "{id} requires enabled {} revision {}",
                        d.id,
                        d.minimum
                    );
                }
                if !deps.is_subset(&ready) {
                    continue;
                }
                for t in &p.translations {
                    ensure!(
                        &t.target == *id || deps.contains(&t.target),
                        "undeclared translation target {}",
                        t.target
                    );
                    let target = &all[&t.target].package;
                    let mut seen = BTreeSet::new();
                    for label in &t.labels {
                        ensure!(
                            target.has_key(&label.key)
                                && valid_text(&label.text, 192)
                                && seen.insert(&label.key),
                            "invalid translation {}",
                            label.key
                        );
                        if item.enabled {
                            let key = format!("{}#{}", t.target, label.key);
                            ensure!(
                                labels
                                    .entry(t.locale.as_str().into())
                                    .or_default()
                                    .insert(key, label.text.clone())
                                    .is_none(),
                                "conflicting translation on {}",
                                label.key
                            );
                        }
                    }
                }
                ready.insert(*id);
            }
            ensure!(ready.len() > before, "cyclic extension dependencies");
        }
        Ok(labels)
    }
}
