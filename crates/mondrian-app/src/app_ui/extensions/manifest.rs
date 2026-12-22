//! Bounded workbench declarations, including optional inline Wasm. No paths or raw Actions.
use super::artifact::Artifact;
use super::language::{Language, Tag};
use super::{access::Plans, plan::Plan};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_provider: Option<super::provider::Declaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_worker: Option<super::provider::Declaration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_permissions: Vec<Permission>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clip_actions: Vec<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publisher: Option<String>,
}

#[derive(Serialize)]
pub(super) struct ResolvedDependency<'a> {
    pub id: &'a str,
    pub minimum: u32,
    pub pinned: bool,
    pub revision: u32,
    pub publisher: Option<&'a str>,
    pub enabled: bool,
}

impl super::Snapshot {
    // Resolve only from the snapshot under review. The active projection
    // may still have a different version or a suspended dependency.
    pub(super) fn dependencies(&self, id: &str) -> Vec<ResolvedDependency<'_>> {
        let Some(item) = self.inventory.find(id) else {
            return Vec::new();
        };
        item.package
            .requires
            .iter()
            .map(|d| {
                let target = self.inventory.find(&d.id).expect("validated dependency");
                ResolvedDependency {
                    id: &d.id,
                    minimum: d.minimum,
                    pinned: d.publisher.is_some(),
                    revision: target.package.revision,
                    publisher: target.package.publisher(),
                    enabled: target.enabled,
                }
            })
            .collect()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum Step {
    Builtin(String),
    Action {
        action: super::plan::PublicAction,
    },
    Title {
        title_text: TitleEdit,
    },
    Range {
        range: super::range::Range,
    },
    Set {
        set: super::broker::Setting,
    },
    Adjust {
        adjust: super::broker::Setting,
    },
    Wasm {
        wasm: Transform,
    },
    JavaScript {
        javascript: ScriptTransform,
    },
    Runtime {
        runtime: RuntimeTransform,
    },
    Native {
        native: NativeTransform,
    },
    Import {
        import: Vec<super::broker::Field>,
    },
    Fetch {
        fetch: super::network::Import,
    },
    Paste {
        paste_settings: Vec<super::broker::Field>,
    },
    Copy {
        copy_settings: Vec<super::broker::Field>,
    },
    Save {
        save_settings: Vec<super::broker::Field>,
    },
    ShotList {
        save_shot_list: Vec<super::query::Readout>,
    },
    Call {
        command: String,
    },
    Seek {
        offset_frames: i32,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Transform {
    #[serde(default)]
    pub abi: Abi,
    #[serde(default)]
    pub input: Input,
    pub fields: Vec<super::broker::Field>,
    pub module: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScriptTransform {
    pub api: u32,
    #[serde(default, skip_serializing_if = "Input::is_selection")]
    pub input: Input,
    pub reads: Vec<super::query::Query>,
    pub fields: Vec<super::broker::Field>,
    pub source: String,
}

/// Source evaluated by an explicitly pinned, independently approved provider.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuntimeTransform {
    pub api: u32,
    #[serde(default, skip_serializing_if = "Input::is_selection")]
    pub input: Input,
    pub reads: Vec<super::query::Query>,
    pub fields: Vec<super::broker::Field>,
    pub source: String,
    pub provider: super::provider::Requirement,
}

/// Select an entry of this package's reviewed native worker image.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeTransform {
    pub api: u32,
    #[serde(default, skip_serializing_if = "Input::is_selection")]
    pub input: Input,
    pub reads: Vec<super::query::Query>,
    pub fields: Vec<super::broker::Field>,
    pub entry: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Abi {
    #[default]
    Scalar,
    BatchV1 {
        reads: Vec<super::query::Query>,
    },
}

impl Abi {
    pub(super) fn reads_time(&self) -> bool {
        matches!(self, Self::BatchV1 { reads } if reads.iter().any(|q| matches!(q, super::query::Query::Timing(_))))
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Input {
    #[default]
    Selection,
    Metadata,
    Network(super::network::Endpoint),
}

impl Input {
    pub(super) fn is_selection(&self) -> bool {
        matches!(self, Self::Selection)
    }

    pub(super) fn network_endpoint(&self) -> Option<&super::network::Endpoint> {
        match self {
            Self::Network(endpoint) => Some(endpoint),
            _ => None,
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        if let Some(endpoint) = self.network_endpoint() {
            endpoint.parse()?;
        }
        Ok(())
    }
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

pub(super) const MAX_BUTTONS: usize = 8;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum TitleEdit {
    Replace,
}

impl Command {
    // A Web document can request an operation, but the host must own
    // confirmation. Only a standalone save goes through the native picker.
    fn requires_confirmation(&self) -> bool {
        self.preview
            || matches!(
                self.steps.as_slice(),
                [Step::Save { .. } | Step::ShotList { .. }]
            )
    }

    pub fn is_panel_form(&self) -> bool {
        !self.steps.is_empty()
            && self.steps.iter().all(|s| matches!(s, Step::Title { .. } | Step::Range { .. }))
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<super::web::Web>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<super::provider::Requirement>,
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
    TimelineClip,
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
    pub package: Artifact,
    // One inert revision only. No old grants, dependency edges or active plans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Artifact>,
    pub enabled: bool,
    // The active projection alone can carry temporary access. Neither a
    // manifest nor a saved inventory can declare or restore these decisions.
    #[serde(skip)]
    temporary: BTreeMap<Permission, Option<super::AuthoringSessionId>>,
    pub allow_edit: bool,
    #[serde(default)]
    pub allow_selection: bool,
    #[serde(default)]
    pub allow_compute: bool,
    #[serde(default)]
    pub allow_metadata: bool,
    #[serde(default)]
    pub allow_copy: bool,
    #[serde(default)]
    pub allow_paste: bool,
    #[serde(default)]
    pub allow_save: bool,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_approval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_approval: Option<String>,
    pub allow_language: bool,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Permission {
    Edit,
    Language,
    Selection,
    Compute,
    Metadata,
    Copy,
    Paste,
    Save,
    Network,
    #[serde(rename = "provide-runtime")]
    ProvideRuntime,
    #[serde(rename = "execute-native")]
    ExecuteNative,
}

impl Permission {
    pub const ALL: [Self; 11] = [
        Self::Edit,
        Self::Language,
        Self::Selection,
        Self::Compute,
        Self::Metadata,
        Self::Copy,
        Self::Paste,
        Self::Save,
        Self::Network,
        Self::ProvideRuntime,
        Self::ExecuteNative,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Edit => "edit",
            Self::Language => "language",
            Self::Selection => "selection",
            Self::Compute => "compute",
            Self::Metadata => "metadata",
            Self::Copy => "copy",
            Self::Paste => "paste",
            Self::Save => "save",
            Self::Network => "network",
            Self::ProvideRuntime => "provide-runtime",
            Self::ExecuteNative => "execute-native",
        }
    }
}

impl Installed {
    pub fn has(&self, permission: Permission) -> bool {
        self.temporary.contains_key(&permission) || self.saved(permission)
    }

    // Panels can read selection without invoking a command. Check the
    // owning permission itself, including during a project transition.
    pub fn may_read_selection(&self, state: &super::AppState) -> bool {
        self.may_access(state, Permission::Selection)
    }

    pub fn may_access(&self, state: &super::AppState, permission: Permission) -> bool {
        !state.project_lifecycle_blocks_actions()
            && match self.temporary.get(&permission) {
                Some(Some(id)) => Some(*id) == state.authoring_session_id(),
                Some(None) => true,
                None => self.saved(permission),
            }
    }

    pub fn has_temporary(&self) -> bool {
        !self.temporary.is_empty()
    }

    pub fn temporary(&self, permission: Permission) -> bool {
        self.temporary.contains_key(&permission)
    }

    fn saved(&self, permission: Permission) -> bool {
        match permission {
            Permission::Edit => self.allow_edit,
            Permission::Language => self.allow_language,
            Permission::Selection => self.allow_selection,
            Permission::Compute => self.allow_compute,
            Permission::Metadata => self.allow_metadata,
            Permission::Copy => self.allow_copy,
            Permission::Paste => self.allow_paste,
            Permission::Save => self.allow_save,
            Permission::Network => self.allow_network,
            Permission::ProvideRuntime => self.runtime_approval.is_some(),
            Permission::ExecuteNative => self.native_approval.is_some(),
        }
    }

    fn set(&mut self, permission: Permission, granted: bool) {
        match permission {
            Permission::Edit => self.allow_edit = granted,
            Permission::Language => self.allow_language = granted,
            Permission::Selection => self.allow_selection = granted,
            Permission::Compute => self.allow_compute = granted,
            Permission::Metadata => self.allow_metadata = granted,
            Permission::Copy => self.allow_copy = granted,
            Permission::Paste => self.allow_paste = granted,
            Permission::Save => self.allow_save = granted,
            Permission::Network => self.allow_network = granted,
            Permission::ProvideRuntime => {
                self.runtime_approval =
                    granted.then(|| self.package.signed_publication()).flatten();
            }
            Permission::ExecuteNative => {
                self.native_approval = granted.then(|| self.package.signed_publication()).flatten();
            }
        }
    }

    // Each revision starts with optional access off. The candidate retains
    // required grants only after explicit authorization of this revision.
    pub fn proposed(package: Artifact, enabled: bool) -> Self {
        let mut item = Self {
            package,
            previous: None,
            temporary: BTreeMap::new(),
            enabled,
            allow_selection: false,
            allow_language: false,
            allow_edit: false,
            allow_compute: false,
            allow_metadata: false,
            allow_copy: false,
            allow_paste: false,
            allow_save: false,
            allow_network: false,
            runtime_approval: None,
            native_approval: None,
        };
        item.grant_required();
        item
    }

    pub fn grant_optional(&mut self, permission: Permission) -> Result<()> {
        self.check_optional(permission)?;
        self.set(permission, true);
        Ok(())
    }

    pub fn project_access(&self, permission: Permission) -> bool {
        self.temporary.get(&permission).is_some_and(Option::is_some)
    }

    pub fn grant_temporary(
        &mut self,
        permission: Permission,
        project: Option<super::AuthoringSessionId>,
    ) -> Result<()> {
        // Active UI language bundles remain pinned across activations.
        ensure!(
            self.enabled && permission != Permission::Language,
            "temporary access unavailable"
        );
        self.check_optional(permission)?;
        self.temporary.insert(permission, project);
        Ok(())
    }

    pub fn revoke_temporary(&mut self, permission: Option<Permission>) -> Result<()> {
        if let Some(p) = permission {
            ensure!(
                self.temporary.remove(&p).is_some(),
                "temporary permission not granted"
            );
        } else {
            ensure!(self.has_temporary(), "no temporary permissions");
            self.temporary.clear();
        }
        Ok(())
    }

    fn check_optional(&self, permission: Permission) -> Result<()> {
        ensure!(
            self.package.optional_permissions.contains(&permission),
            "not an optional permission"
        );
        ensure!(!self.has(permission), "permission already granted");
        Ok(())
    }

    pub fn grant_required(&mut self) {
        for p in Permission::ALL {
            if !self.package.optional_permissions.contains(&p) {
                self.set(p, self.package.requests(p));
            }
        }
    }
}

/// User-owned activation and exact deployment selection for the official
/// optional runtime. Installed artifacts are independently verified before use.
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OfficialWebSettings {
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<String>,
}

impl OfficialWebSettings {
    fn validate(&self) -> Result<()> {
        let valid = |version: &str| {
            version.len() <= 32
                && version.split('.').count() == 3
                && version.split('.').all(|part| {
                    !part.is_empty()
                        && part.bytes().all(|b| b.is_ascii_digit())
                        && part.parse::<u32>().is_ok()
                })
        };
        ensure!(
            self.selected.as_deref().is_none_or(valid)
                && self.previous.as_deref().is_none_or(valid)
                && self.previous.as_ref().is_none_or(|previous| self
                    .selected
                    .as_ref()
                    .is_some_and(|selected| selected != previous)),
            "invalid official Web runtime selection"
        );
        Ok(())
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    // A distinct publication identity even when a subsequent grant or
    // rollback restores the same semantic inventory content.
    #[serde(default, skip_serializing_if = "super::Uuid::is_nil")]
    pub publication: super::Uuid,
    pub packages: Vec<Installed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip_actions: Option<String>,
    #[serde(default)]
    pub web_runtime: OfficialWebSettings,
}

pub(super) fn package_id(id: &str) -> bool {
    id.len() <= 128 && id.contains('.') && id.split('.').all(segment)
}

pub(super) fn segment(s: &str) -> bool {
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
    pub fn permissions(&self) -> impl Iterator<Item = Permission> + '_ {
        Permission::ALL.into_iter().filter(move |p| self.requests(*p))
    }

    pub(super) fn network_endpoints(&self) -> impl Iterator<Item = &super::network::Endpoint> {
        self.commands
            .iter()
            .flat_map(|command| &command.steps)
            .filter_map(Step::network_endpoint)
    }

    fn requests(&self, permission: Permission) -> bool {
        match permission {
            Permission::ProvideRuntime => self.runtime_provider.is_some(),
            Permission::ExecuteNative => self.native_worker.is_some(),
            Permission::Language => {
                !self.languages.is_empty() || self.translations.iter().any(|t| t.target != self.id)
            }
            Permission::Compute
                if self
                    .windows
                    .iter()
                    .any(|w| w.web.as_ref().is_some_and(super::web::Web::has_script)) =>
            {
                true
            }
            Permission::Selection
                if self.windows.iter().any(|w| {
                    w.layout.as_ref().is_some_and(super::layout::Layout::reads_selection)
                        || w.web.as_ref().is_some_and(super::web::Web::reads_selection)
                }) =>
            {
                true
            }
            _ => self
                .commands
                .iter()
                .flat_map(|c| &c.steps)
                .any(|s| s.permissions().contains(&permission)),
        }
    }

    fn has_key(&self, name: &str) -> bool {
        self.commands.iter().any(|c| c.id == name) || self.windows.iter().any(|w| w.id == name)
    }

    // One native role per package. Reusable providers and their native guests
    // are independently installable, reviewable and revocable.
    pub(super) fn worker_declaration(&self) -> Option<(Permission, &super::provider::Declaration)> {
        self.runtime_provider
            .as_ref()
            .map(|declaration| (Permission::ProvideRuntime, declaration))
            .or_else(|| {
                self.native_worker
                    .as_ref()
                    .map(|declaration| (Permission::ExecuteNative, declaration))
            })
    }

    fn validate(&self, owner: &Installed) -> Result<()> {
        ensure!(
            self.api == 1 && self.revision > 0,
            "unsupported api or revision"
        );
        ensure!(package_id(&self.id), "invalid or reserved package id");
        ensure!(
            self.commands.len() <= 64 && self.windows.len() <= 16 && self.requires.len() <= 32,
            "too many contributions"
        );
        ensure!(
            self.runtime_provider.is_none() || self.native_worker.is_none(),
            "runtime provider and native guest require separate package identities"
        );
        if let Some(native) = &self.native_worker {
            ensure!(
                !native.has_script_language()
                    && native.inspect().service == mondrian_extension_runtime::provider_compute::SERVICE
                    && self.commands.iter().flat_map(|c| &c.steps).any(|s| matches!(s, Step::Native { .. })),
                "native worker must implement the batch-transform service and declare a native command"
            );
        }
        if let Some((permission, declaration)) = self.worker_declaration() {
            ensure!(
                owner.package.publisher().is_some(),
                "native worker must be signed"
            );
            ensure!(
                !self.optional_permissions.contains(&permission),
                "native execution requires dedicated approval"
            );
            let approval = match permission {
                Permission::ProvideRuntime => &owner.runtime_approval,
                Permission::ExecuteNative => &owner.native_approval,
                _ => unreachable!("native role"),
            };
            if approval.is_some() {
                ensure!(
                    *approval == owner.package.signed_publication(),
                    "native approval belongs to another publication"
                );
            }
            declaration.validate()?;
        }
        ensure!(
            self.runtime_provider.is_some()
                || !self.commands.is_empty()
                || !self.windows.is_empty()
                || !self.languages.is_empty()
                || !self.translations.is_empty(),
            "empty package"
        );
        // Validate every contribution even if a grant is missing. A stored
        // grant must correspond to an operation in this revision.
        ensure!(
            self.optional_permissions.len() <= Permission::ALL.len(),
            "too many optional permissions"
        );
        for (i, p) in self.optional_permissions.iter().enumerate() {
            ensure!(
                !self.optional_permissions[..i].contains(p) && self.requests(*p),
                "unknown or duplicate optional permission"
            );
        }
        for p in Permission::ALL {
            if owner.has(p) {
                ensure!(self.requests(p), "unrequested permission");
            } else if owner.enabled && !self.optional_permissions.contains(&p) {
                ensure!(!self.requests(p), "requires explicit --allow-{}", p.name());
            }
        }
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
        ensure!(
            self.clip_actions.len() <= 8
                && self.clip_actions.iter().collect::<BTreeSet<_>>().len()
                    == self.clip_actions.len(),
            "too many or duplicate clip actions"
        );
        ensure!(
            self.clip_actions.iter().all(|id| self.commands.iter().any(|c| c.id == *id)),
            "unknown clip action"
        );
        for c in self.commands.iter().filter(|c| c.is_panel_form()) {
            ensure!(
                c.menus.is_empty()
                    && !self.clip_actions.contains(&c.id)
                    && self.windows.iter().any(|w| w.web.is_some() && w.buttons.contains(&c.id)),
                "input requires a Web panel"
            );
        }
        for w in &self.windows {
            ensure!(!w.menus.is_empty(), "missing menu for {}", w.id);
            if let Some(pin) = &w.provider {
                ensure!(w.web.is_some(), "only Web windows can request a runtime");
                pin.validate(&self.id)?;
            }
            if let Some(web) = &w.web {
                ensure!(
                    w.dock && w.layout.is_none(),
                    "Web requires a dedicated dock"
                );
                web.validate(&w.buttons, &self.commands)?;
                ensure!(
                    w.buttons.iter().all(|id| self
                        .commands
                        .iter()
                        .any(|c| &c.id == id && c.requires_confirmation())),
                    "Web commands require host review"
                );
            }
            if let Some(layout) = &w.layout {
                ensure!(
                    w.dock && w.buttons.is_empty(),
                    "layout requires a dock without buttons"
                );
                layout.validate(self)?;
            } else {
                ensure!(
                    w.buttons.len() <= MAX_BUTTONS && (w.web.is_some() || !w.buttons.is_empty()),
                    "invalid window {}",
                    w.id
                );
            }
            ensure!(
                w.buttons.iter().all(|id| self
                    .commands
                    .iter()
                    .any(|c| &c.id == id && (w.web.is_some() || !c.is_panel_form()))),
                "unknown button command"
            );
        }
        Ok(())
    }
}

pub(super) type Labels = BTreeMap<String, BTreeMap<String, String>>;

impl Inventory {
    // None inside the map means the user selected the wider load lifetime.
    // Compile one scope guard per activation, never scan packages per frame.
    pub fn project_scope(&self) -> Result<Option<super::AuthoringSessionId>> {
        let mut ids = self.packages.iter().flat_map(|i| i.temporary.values().flatten().copied());
        let scope = ids.next();
        ensure!(ids.all(|id| Some(id) == scope), "mixed project grants");
        Ok(scope)
    }

    pub fn end_project_access(&mut self) {
        for item in &mut self.packages {
            item.temporary.retain(|_, project| project.is_none());
        }
    }

    pub fn disabled_since<'a>(
        &'a self,
        previous: &'a Inventory,
    ) -> impl Iterator<Item = &'a Installed> {
        self.packages.iter().filter(move |i| {
            !i.enabled && previous.find(&i.package.id).is_some_and(|old| old.enabled)
        })
    }

    pub fn find(&self, id: &str) -> Option<&Installed> {
        self.packages.iter().find(|i| i.package.id == id)
    }

    pub fn has_temporary(&self) -> bool {
        self.packages.iter().any(Installed::has_temporary)
    }

    // Disable the active reverse dependency closure in the same publication.
    // Reauthorizing the root never implicitly enables any other package.
    pub fn revoke(&mut self, id: &str, permission: Option<Permission>) -> Result<()> {
        let owner = self
            .packages
            .iter_mut()
            .find(|i| i.package.id == id)
            .context("package not installed")?;
        if let Some(p) = permission {
            ensure!(owner.has(p), "permission is not granted");
            owner.set(p, false);
            if owner.package.optional_permissions.contains(&p) {
                return Ok(());
            }
        } else {
            ensure!(
                Permission::ALL.into_iter().any(|p| owner.has(p)),
                "no grants to revoke"
            );
            for p in Permission::ALL {
                owner.set(p, false);
            }
            if owner
                .package
                .permissions()
                .all(|p| owner.package.optional_permissions.contains(&p))
            {
                return Ok(());
            }
        }
        self.suspend(id)
    }

    // Runtime faults use the same dependency closure, but only on an
    // in-memory projection. They must never change the user's grants.
    pub fn suspend(&mut self, id: &str) -> Result<()> {
        let owner = self
            .packages
            .iter_mut()
            .find(|i| i.package.id == id)
            .context("package not installed")?;
        owner.enabled = false;
        owner.temporary.clear();
        let mut disabled = BTreeSet::from([id.to_owned()]);
        loop {
            let count = disabled.len();
            for item in &mut self.packages {
                if item.enabled
                    && item.package.requires.iter().any(|dep| disabled.contains(&dep.id))
                {
                    item.enabled = false;
                    item.temporary.clear();
                    disabled.insert(item.package.id.clone());
                }
            }
            if disabled.len() == count {
                if self.clip_actions.as_ref().is_some_and(|provider| disabled.contains(provider)) {
                    self.clip_actions = None;
                }
                return Ok(());
            }
        }
    }

    // Validate even disabled packages, but only active dependencies must be enabled.
    // Removal and upgrades cannot silently strand an installed translation provider.
    pub fn validate(
        &self,
        builtins: &super::Builtins,
        bundled: &Installed,
    ) -> Result<(Labels, Plans)> {
        let mut plans = Plans::default();
        self.web_runtime.validate()?;
        ensure!(self.packages.len() <= 128, "too many installed packages");
        ensure!(
            self.packages.iter().all(|i| !i.package.id.starts_with("mondrian.")
                && i.package.requires.iter().all(|d| !d.id.starts_with("mondrian."))),
            "reserved package id"
        );
        if let Some(id) = &self.clip_actions {
            ensure!(
                self.find(id).is_some_and(|i| i.enabled && !i.package.clip_actions.is_empty()),
                "unavailable clip action provider"
            );
        }
        let mut all = BTreeMap::new();
        for item in self.packages.iter().chain([bundled]) {
            let p = &item.package;
            if let Some(previous) = &item.previous {
                ensure!(
                    previous.id == p.id
                        && previous.publisher() == p.publisher()
                        && previous.revision > 0
                        && previous.revision < p.revision,
                    "invalid rollback identity for {}",
                    p.id
                );
            }
            p.validate(item).with_context(|| format!("package {}", p.id))?;
            for command in &p.commands {
                let key = format!("{}#{}", p.id, command.id);
                let plan = Plan::compile(p, command, builtins)
                    .with_context(|| format!("invalid command {key}"))?;
                if p.clip_actions.contains(&command.id) {
                    ensure!(
                        !plan.writes.is_empty() && plan.operations.is_empty(),
                        "clip actions require a clip edit without a command prefix"
                    );
                }
                plans.admit(key, item, plan);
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
                    if let Some(expected) = &d.publisher {
                        ensure!(
                            dep.package.publisher() == Some(expected.as_str()),
                            "unexpected publisher for dependency {}",
                            d.id
                        );
                    }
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
                        if item.enabled && (t.target == p.id || item.allow_language) {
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
