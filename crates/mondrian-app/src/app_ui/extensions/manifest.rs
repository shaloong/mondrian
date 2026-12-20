//! Bounded workbench declarations, including optional inline Wasm. No paths or raw Actions.
use super::language::{Language, Tag};
use super::plan::{Plan, Plans};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Serialize, Deserialize)]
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Dependency {
    id: String,
    minimum: u32,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Builtin(String),
    Set { set: super::broker::Setting },
    Adjust { adjust: super::broker::Setting },
    Wasm { wasm: Transform },
    Call { command: String },
    Seek { offset_frames: i32 },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transform {
    pub fields: Vec<super::broker::Field>,
    pub module: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command {
    pub id: String,
    pub title: String,
    pub steps: Vec<Step>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub menus: Vec<Slot>,
    #[serde(default)]
    pub when: When,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Window {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub buttons: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<super::layout::Layout>,
    #[serde(default)]
    pub dock: bool,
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Translation {
    target: String,
    locale: Tag,
    labels: Vec<Label>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Label {
    pub key: String,
    pub text: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installed {
    pub package: Package,
    pub enabled: bool,
    pub allow_edit: bool,
    #[serde(default)]
    pub allow_selection: bool,
    #[serde(default)]
    pub allow_compute: bool,
    pub allow_language: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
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

impl Package {
    pub fn requires_compute(&self) -> bool {
        self.commands
            .iter()
            .flat_map(|c| &c.steps)
            .any(|s| matches!(s, Step::Wasm { .. }))
    }

    pub fn requires_selection(&self) -> bool {
        self.commands
            .iter()
            .flat_map(|c| &c.steps)
            .any(|s| matches!(s, Step::Adjust { .. } | Step::Wasm { .. }))
            || self
                .windows
                .iter()
                .any(|w| w.layout.as_ref().is_some_and(super::layout::Layout::reads_selection))
    }

    pub fn requires_language(&self) -> bool {
        !self.languages.is_empty() || self.translations.iter().any(|t| t.target != self.id)
    }

    fn has_key(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c.id == name) || self.windows.iter().any(|w| w.id == name)
    }

    fn validate(&self, owner: &Installed) -> Result<()> {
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
            owner.allow_language || !self.requires_language(),
            "UI languages and third-party translations require explicit --allow-language"
        );
        ensure!(
            owner.allow_selection || !self.requires_selection(),
            "selection values require explicit --allow-selection"
        );
        ensure!(
            owner.allow_compute || !self.requires_compute(),
            "Wasm transforms require explicit --allow-compute"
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
        for w in &self.windows {
            ensure!(!w.menus.is_empty(), "missing menu for {}", w.id);
            if let Some(layout) = &w.layout {
                ensure!(
                    w.dock && w.buttons.is_empty(),
                    "layout requires a dock without buttons"
                );
                layout.validate(self)?;
            } else {
                ensure!(
                    (1..=8).contains(&w.buttons.len()),
                    "invalid window {}",
                    w.id
                );
            }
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
    pub fn validate(&self, builtins: &super::Builtins) -> Result<(Labels, Plans)> {
        let mut plans = Plans::new();
        ensure!(self.packages.len() <= 128, "too many installed packages");
        let mut all = BTreeMap::new();
        for item in &self.packages {
            let p = &item.package;
            p.validate(item).with_context(|| format!("package {}", p.id))?;
            for command in &p.commands {
                let key = format!("{}#{}", p.id, command.id);
                let plan = Plan::compile(p, command, item.allow_edit, builtins)
                    .with_context(|| format!("invalid command {key}"))?;
                if item.enabled {
                    plans.insert(key, plan);
                }
            }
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
        Ok((labels, plans))
    }
}
