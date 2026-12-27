//! Discovery is metadata-only. The enclosing verified artifact owns the
//! provider ID, publisher and revision. No manifest supplies a trusted role,
//! executable path or launch policy.
use super::manifest::{package_id, segment, Installed, Package, Permission, Window};
use super::plan::RuntimeCommand;
use super::{query::Readout, runtime_images::LaunchImage, storage, Snapshot};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

pub(super) const WEB_PROTOCOL: u32 = mondrian_extension_runtime::WEB_PROVIDER_PROTOCOL;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    service: String,
    protocols: Vec<u32>,
    workers: Vec<Worker>,
    #[serde(default)]
    web_script: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script_language: Option<ScriptLanguage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LineComment {
    Slash,
    Hash,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScriptLanguage {
    pub name: String,
    pub extension: String,
    pub comment: LineComment,
}

impl ScriptLanguage {
    fn validate(&self) -> Result<()> {
        ensure!(
            super::manifest::valid_text(&self.name, 64)
                && self.extension.len() <= 12
                && segment(&self.extension)
                && self.extension.bytes().all(|c| c.is_ascii_alphanumeric()),
            "invalid script language"
        );
        Ok(())
    }

    pub(super) fn header(&self) -> &'static str {
        match self.comment {
            LineComment::Slash => "// mondrian-script ",
            LineComment::Hash => "# mondrian-script ",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditorLanguage {
    pub provider: Requirement,
    pub language: ScriptLanguage,
}

impl EditorLanguage {
    pub(super) fn validate(&self) -> Result<()> {
        self.provider.validate(super::draft::GUEST)?;
        self.language.validate()
    }

    pub(super) fn label(&self) -> String {
        format!("{} · {}", self.language.name, self.provider.id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Worker {
    pub os: String,
    pub arch: String,
    pub blake3: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<super::bundle::Spec>,
}

pub(super) const MAX_IMAGE: u64 = 512 * 1024 * 1024;

pub(super) fn image_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Worker {
    /// Compare the bytes selected by the user with this signed target.
    /// This receipt cannot authorize a later open or a native launch.
    pub(super) fn verify_file(&self, path: &std::path::Path) -> Result<u64> {
        self.verify_artifact(path, None)
    }

    pub(super) fn verify_artifact(
        &self,
        path: &std::path::Path,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<u64> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = storage::open_bounded(path, MAX_IMAGE)?;
        let mut digest = blake3::Hasher::new();
        let mut reader = (&mut file).take(MAX_IMAGE + 1);
        let bytes = std::io::copy(&mut reader, &mut digest)?;
        ensure!(bytes > 0 && bytes <= MAX_IMAGE, "invalid worker image size");
        ensure!(
            digest.finalize().to_string() == self.blake3,
            "worker digest mismatch"
        );
        if let Some(bundle) = &self.bundle {
            file.seek(SeekFrom::Start(0))?;
            super::bundle::check_or_extract(&mut file, bundle, None, stop)?;
        }
        Ok(bytes)
    }
}

#[derive(Serialize)]
pub(super) struct Inspection<'a> {
    pub service: &'a str,
    pub protocol: Option<u32>,
    pub worker: Option<&'a Worker>,
    pub web_script: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script_language: Option<&'a ScriptLanguage>,
    pub launch: Blocker,
}

impl Declaration {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(segment(&self.service), "invalid runtime service");
        ensure!(
            !self.web_script || self.service == "web-ui",
            "web script requires the web-ui service"
        );
        if let Some(language) = &self.script_language {
            ensure!(
                self.service == mondrian_extension_runtime::provider_compute::SERVICE,
                "script language requires the batch-transform service"
            );
            language.validate()?;
        }
        let mut protocols = BTreeSet::new();
        ensure!(
            (1..=16).contains(&self.protocols.len())
                && self.protocols.iter().all(|&p| p != 0 && protocols.insert(p)),
            "invalid runtime protocols"
        );
        ensure!(
            (1..=32).contains(&self.workers.len()),
            "invalid worker count"
        );
        let mut platforms = BTreeSet::new();
        for worker in &self.workers {
            ensure!(
                segment(&worker.os)
                    && worker.arch.len() <= 48
                    && worker.arch.split('_').all(|part| !part.is_empty()
                        && part.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
                    && platforms.insert((&worker.os, &worker.arch)),
                "invalid or duplicate runtime target"
            );
            ensure!(image_digest(&worker.blake3), "invalid worker digest");
            if let Some(bundle) = &worker.bundle {
                bundle.validate()?;
            }
        }
        Ok(())
    }

    pub(super) fn has_script_language(&self) -> bool {
        self.script_language.is_some()
    }

    pub(super) fn inspect(&self) -> Inspection<'_> {
        // A matching target is a candidate. Actual image integrity, OS
        // confinement and protocol readiness are checked on each launch.
        let expected = mondrian_extension_runtime::provider_service_protocol(&self.service);
        let protocol = self.protocols.contains(&expected).then_some(expected);
        let worker = self
            .workers
            .iter()
            .find(|w| w.os == std::env::consts::OS && w.arch == std::env::consts::ARCH);
        let launch = if protocol.is_none() {
            Blocker::UnsupportedProtocol
        } else if worker.is_none() {
            Blocker::UnsupportedTarget
        } else if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            Blocker::ReadyToLaunch
        } else {
            Blocker::IsolationUnavailable
        };
        Inspection {
            service: &self.service,
            protocol,
            worker,
            web_script: self.web_script,
            script_language: self.script_language.as_ref(),
            launch,
        }
    }
}

// Optional at the package boundary, mandatory for the specific entry. A
// provider pin is never satisfied by the in-host renderer or by an alias.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Requirement {
    pub id: String,
    pub minimum: u32,
    pub publisher: String,
}

impl Requirement {
    pub(super) fn validate(&self, guest: &str) -> Result<()> {
        ensure!(
            package_id(&self.id)
                && !self.id.starts_with("mondrian.")
                && self.id != guest
                && self.minimum > 0,
            "invalid runtime provider"
        );
        super::artifact::publisher_key(&self.publisher)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Blocker {
    MissingProvider,
    PublisherMismatch,
    RevisionTooOld,
    WrongService,
    PermissionRequired,
    Disabled,
    UnsupportedProtocol,
    UnsupportedFeature,
    UnsupportedTarget,
    #[cfg(windows)]
    UnsupportedRelease,
    IsolationUnavailable,
    ReadyToLaunch,
}

impl Blocker {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::MissingProvider => "extension-runtime-missing",
            Self::PublisherMismatch => "extension-runtime-publisher",
            Self::RevisionTooOld => "extension-runtime-revision",
            Self::WrongService => "extension-runtime-service",
            Self::PermissionRequired => "extension-runtime-permission",
            Self::Disabled => "extension-off",
            Self::UnsupportedProtocol => "extension-runtime-protocol",
            Self::UnsupportedFeature => "extension-runtime-feature",
            Self::UnsupportedTarget => "extension-runtime-target",
            #[cfg(windows)]
            Self::UnsupportedRelease => "extension-runtime-release-unavailable",
            Self::IsolationUnavailable => "extension-runtime-isolation",
            Self::ReadyToLaunch => "extension-runtime-ready-to-launch",
        }
    }
}

/// The saved inventory publication is the authority for a mounted provider.
/// A restored grant or enable decision cannot revive an earlier instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Publication {
    path: PathBuf,
    source: storage::Source,
}

impl Publication {
    fn is_published(snapshot: &Snapshot) -> bool {
        snapshot.publication_path.is_some() && matches!(snapshot.source, storage::Source::File(_))
    }

    pub(super) fn from_snapshot(snapshot: &Snapshot) -> Option<Self> {
        let storage::Source::File(_) = snapshot.source else {
            return None;
        };
        Some(Self {
            path: snapshot.publication_path.clone()?,
            source: snapshot.source,
        })
    }

    fn authorize(&self) -> Result<()> {
        storage::check_source(&self.path, self.source)
    }
}

pub(super) const OFFICIAL_WEB_ID: &str = "mondrian.web-ui";

/// Both engine sources obey the saved publication and the same workbench
/// session. Only the signed third-party target needs materialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WebProvider {
    Official {
        publication: Publication,
        release: Option<String>,
    },
    Native(NativeBinding),
}

impl WebProvider {
    pub(super) fn authorize(&self) -> Result<()> {
        match self {
            Self::Official { publication, .. } => publication.authorize(),
            Self::Native(binding) => binding.authorize(),
        }
    }
}

/// An owned, exact publication and provider target, resolved by the
/// workbench. Each guest invocation or mounted window has a private instance.
/// No worker path or authority can be selected by incoming IPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NativeBinding {
    publication: Publication,
    owner: String,
    revision: u32,
    publisher: String,
    guest: String,
    endpoint: Endpoint,
    worker: Worker,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Endpoint {
    Window(String),
    Command(String),
    Draft(Box<EditorLanguage>),
}

impl NativeBinding {
    pub(super) fn authorize(&self) -> Result<()> {
        // Admission checks the exact reviewed publication without holding
        // its writer lock across blocking provider IPC.
        self.publication.authorize()
    }

    pub(super) fn materialize(
        &self,
        stop: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<LaunchImage> {
        let (inventory, source) = storage::load_base(&self.publication.path)?;
        ensure!(
            source == self.publication.source,
            "runtime provider publication changed"
        );
        let mut snapshot = Snapshot::compile(inventory)?;
        snapshot.source = source;
        snapshot.publication_path = Some(self.publication.path.clone());
        let current = match &self.endpoint {
            Endpoint::Window(id) => {
                let guest =
                    snapshot.active_package(&self.guest).context("runtime guest not active")?;
                guest
                    .package
                    .windows
                    .iter()
                    .find(|w| &w.id == id)
                    .and_then(|window| snapshot.native_binding(&guest.package, window))
            }
            Endpoint::Command(id) => snapshot.command_binding(&format!("{}#{id}", self.guest)),
            Endpoint::Draft(language) => snapshot.draft_binding(language),
        };
        ensure!(current.as_ref() == Some(self), "runtime binding changed");
        super::runtime_images::materialize(
            &self.publication.path,
            source,
            &snapshot.inventory,
            &self.worker,
            stop,
        )
    }

    pub(super) fn spawn(
        &self,
        lease: &LaunchImage,
    ) -> Result<mondrian_extension_runtime::Worker<impl mondrian_extension_runtime::Process + use<>>>
    {
        lease.spawn()
    }
}

#[derive(Serialize)]
pub(super) struct Binding<'a> {
    pub id: &'a str,
    pub minimum: Option<u32>,
    pub publisher: Option<&'a str>,
    pub official: bool,
    pub revision: Option<u32>,
    pub service: &'a str,
    pub selection_fields: Vec<Readout>,
    pub actual_publisher: Option<&'a str>,
    pub launch: Blocker,
}

#[derive(Serialize)]
pub(super) struct Consumer<'a> {
    pub guest_enabled: bool,
    #[serde(flatten)]
    pub binding: Binding<'a>,
}

impl Snapshot {
    // The same resolution serves review and actual workbench admission.
    fn web_binding<'a>(&'a self, w: &'a Window) -> Option<Binding<'a>> {
        let selection_fields = w.web.as_ref()?.selection_fields().to_vec();
        let Some(pin) = &w.provider else {
            return Some(Binding {
                id: OFFICIAL_WEB_ID,
                minimum: None,
                publisher: None,
                official: true,
                revision: None,
                service: "web-ui",
                selection_fields,
                actual_publisher: None,
                launch: self.official_web_launch(),
            });
        };
        let mut binding = self.pinned_binding(pin, "web-ui", selection_fields);
        if binding.launch == Blocker::ReadyToLaunch
            && w.web.as_ref().is_some_and(super::web::Web::has_script)
            && !self
                .inventory
                .find(&pin.id)
                .and_then(|p| p.package.runtime_provider.as_ref())
                .is_some_and(|r| r.web_script)
        {
            binding.launch = Blocker::UnsupportedFeature;
        }
        Some(binding)
    }

    fn pin_status(
        &self,
        pin: &Requirement,
        service: &str,
    ) -> (Option<&super::manifest::Installed>, Blocker) {
        let target = self.inventory.find(&pin.id);
        let actual_publisher = target.and_then(|t| t.package.publisher());
        let launch = match target {
            None => Blocker::MissingProvider,
            Some(_) if actual_publisher != Some(pin.publisher.as_str()) => {
                Blocker::PublisherMismatch
            }
            Some(t) if t.package.revision < pin.minimum => Blocker::RevisionTooOld,
            Some(t) => match &t.package.runtime_provider {
                Some(r) if r.service == service => {
                    if !t.has(Permission::ProvideRuntime) {
                        Blocker::PermissionRequired
                    } else if !t.enabled {
                        Blocker::Disabled
                    } else {
                        r.inspect().launch
                    }
                }
                _ => Blocker::WrongService,
            },
        };
        (target, launch)
    }

    fn pinned_binding<'a>(
        &'a self,
        pin: &'a Requirement,
        service: &'static str,
        selection_fields: Vec<Readout>,
    ) -> Binding<'a> {
        let (target, launch) = self.pin_status(pin, service);
        let actual_publisher = target.and_then(|t| t.package.publisher());
        let revision = target.map(|t| t.package.revision);
        Binding {
            id: &pin.id,
            minimum: Some(pin.minimum),
            publisher: Some(&pin.publisher),
            official: false,
            revision,
            service,
            selection_fields,
            actual_publisher,
            launch,
        }
    }

    /// Only independently approved and enabled signed runtimes can be
    /// selected by the native editor. Discovery never executes a provider.
    pub(super) fn editor_languages(&self) -> Vec<EditorLanguage> {
        let mut languages = self
            .inventory
            .packages
            .iter()
            .filter_map(|item| {
                let declaration = item.package.runtime_provider.as_ref()?;
                let choice = EditorLanguage {
                    provider: Requirement {
                        id: item.package.id.clone(),
                        minimum: item.package.revision,
                        publisher: item.package.publisher()?.to_owned(),
                    },
                    language: declaration.script_language.clone()?,
                };
                self.draft_binding(&choice)?;
                Some(choice)
            })
            .collect::<Vec<_>>();
        languages.sort_by(|a, b| a.provider.id.cmp(&b.provider.id));
        languages
    }

    pub(super) fn draft_binding(&self, choice: &EditorLanguage) -> Option<NativeBinding> {
        let service = mondrian_extension_runtime::provider_compute::SERVICE;
        choice.validate().ok()?;
        let target = self.inventory.find(&choice.provider.id)?;
        let declaration = target.package.runtime_provider.as_ref()?;
        if declaration.script_language.as_ref()? != &choice.language {
            return None;
        }
        let binding = self.pinned_binding(&choice.provider, service, Vec::new());
        self.pin_instance(
            super::draft::GUEST,
            Endpoint::Draft(Box::new(choice.clone())),
            binding,
        )
    }

    fn compute_binding<'a>(
        &'a self,
        runtime: &'a super::manifest::RuntimeTransform,
    ) -> Binding<'a> {
        self.pinned_binding(
            &runtime.provider,
            mondrian_extension_runtime::provider_compute::SERVICE,
            if runtime.input.is_selection() {
                runtime.reads.iter().copied().map(Readout::Value).collect()
            } else {
                Vec::new()
            },
        )
    }

    /// A candidate inventory has no live publication yet. Keep the review
    /// projection and the persisted Inspector choice based on configured grants.
    pub(super) fn command_configured(&self, key: &str) -> bool {
        self.plans.contains_key(key)
            && match self.plans.runtime(key) {
                None => true,
                Some(RuntimeCommand::Provider(runtime)) => {
                    self.pin_status(
                        &runtime.provider,
                        mondrian_extension_runtime::provider_compute::SERVICE,
                    )
                    .1 == Blocker::ReadyToLaunch
                }
                Some(RuntimeCommand::Native(_)) => self.native_target(key).is_some(),
            }
    }

    pub(super) fn command_available(&self, key: &str) -> bool {
        self.command_configured(key)
            && (self.plans.runtime(key).is_none() || Publication::is_published(self))
    }

    fn native_target(&self, key: &str) -> Option<(&Installed, &Worker)> {
        let (owner, _) = key.split_once('#')?;
        let item = self.active_package(owner)?;
        if !item.has(Permission::ExecuteNative) {
            return None;
        }
        let target = item.package.native_worker.as_ref()?.inspect();
        if target.launch != Blocker::ReadyToLaunch {
            return None;
        }
        Some((item, target.worker?))
    }

    pub(super) fn command_binding(&self, key: &str) -> Option<NativeBinding> {
        let (guest, command) = key.split_once('#')?;
        self.active_package(guest)?;
        let endpoint = Endpoint::Command(command.to_owned());
        match self.plans.runtime(key)? {
            RuntimeCommand::Provider(runtime) => {
                self.pin_instance(guest, endpoint, self.compute_binding(runtime))
            }
            RuntimeCommand::Native(_) => {
                let (owner, worker) = self.native_target(key)?;
                self.bind_worker(guest, endpoint, owner, worker)
            }
        }
    }

    pub(super) fn official_web_launch(&self) -> Blocker {
        if self.inventory.web_runtime.disabled {
            return Blocker::Disabled;
        }
        #[cfg(windows)]
        if super::official_web_windows::release(official_web_version(&self.inventory.web_runtime))
            .is_none()
        {
            return Blocker::UnsupportedRelease;
        }
        if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            Blocker::ReadyToLaunch
        } else {
            Blocker::IsolationUnavailable
        }
    }

    pub(super) fn window_available(&self, p: &Package, w: &Window) -> bool {
        let Some(web) = &w.web else {
            return true;
        };
        if web.has_script()
            && !self.inventory.find(&p.id).is_some_and(|o| o.has(Permission::Compute))
        {
            return false;
        }
        self.web_binding(w).is_some_and(|b| b.launch == Blocker::ReadyToLaunch)
            && (w.provider.is_none()
                || self.publication_path.is_some()
                    && matches!(self.source, storage::Source::File(_)))
    }

    pub(super) fn web_provider(&self, p: &Package, w: &Window) -> Option<WebProvider> {
        w.web.as_ref()?;
        if !self.window_available(p, w) {
            return None;
        }
        if w.provider.is_some() {
            self.native_binding(p, w).map(WebProvider::Native)
        } else {
            Some(WebProvider::Official {
                publication: Publication::from_snapshot(self)?,
                release: official_web_version(&self.inventory.web_runtime).map(str::to_owned),
            })
        }
    }

    pub(super) fn native_binding(&self, p: &Package, w: &Window) -> Option<NativeBinding> {
        w.provider.as_ref()?;
        self.pin_instance(&p.id, Endpoint::Window(w.id.clone()), self.web_binding(w)?)
    }

    fn pin_instance(
        &self,
        guest: &str,
        endpoint: Endpoint,
        binding: Binding<'_>,
    ) -> Option<NativeBinding> {
        if binding.launch != Blocker::ReadyToLaunch {
            return None;
        }
        let target = self.inventory.find(binding.id)?;
        let worker = target.package.runtime_provider.as_ref()?.inspect().worker?;
        self.bind_worker(guest, endpoint, target, worker)
    }

    fn bind_worker(
        &self,
        guest: &str,
        endpoint: Endpoint,
        owner: &Installed,
        worker: &Worker,
    ) -> Option<NativeBinding> {
        Some(NativeBinding {
            publication: Publication::from_snapshot(self)?,
            owner: owner.package.id.clone(),
            revision: owner.package.revision,
            publisher: owner.package.publisher()?.to_owned(),
            guest: guest.to_owned(),
            endpoint,
            worker: worker.clone(),
        })
    }

    fn web_bindings<'a>(
        &'a self,
        p: &'a Package,
        provider: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, Binding<'a>)> {
        p.windows.iter().filter_map(move |w| {
            let binding = self.web_binding(w)?;
            if provider.is_some_and(|id| id != binding.id) {
                return None;
            }
            Some((w.id.as_str(), binding))
        })
    }

    pub(super) fn window_providers<'a>(&'a self, p: &'a Package) -> BTreeMap<&'a str, Binding<'a>> {
        self.web_bindings(p, None).collect()
    }

    fn command_bindings<'a>(
        &'a self,
        p: &'a Package,
    ) -> impl Iterator<Item = (&'a str, Binding<'a>)> {
        p.commands.iter().filter_map(move |command| {
            let key = format!("{}#{}", p.id, command.id);
            let RuntimeCommand::Provider(runtime) = self.plans.runtime(&key)? else {
                return None;
            };
            Some((command.id.as_str(), self.compute_binding(runtime)))
        })
    }

    pub(super) fn command_providers<'a>(
        &'a self,
        p: &'a Package,
    ) -> BTreeMap<&'a str, Binding<'a>> {
        self.command_bindings(p).collect()
    }

    pub(super) fn native_commands<'a>(&'a self, p: &'a Package) -> BTreeMap<&'a str, &'a str> {
        p.commands
            .iter()
            .filter_map(|command| {
                let key = format!("{}#{}", p.id, command.id);
                let RuntimeCommand::Native(native) = self.plans.runtime(&key)? else {
                    return None;
                };
                Some((command.id.as_str(), native.entry.as_str()))
            })
            .collect()
    }

    // This is a review-time query, not an activation dependency or a grant.
    pub(super) fn runtime_consumers<'a>(&'a self, id: &'a str) -> BTreeMap<String, Consumer<'a>> {
        self.inventory
            .packages
            .iter()
            .flat_map(|guest| {
                self.web_bindings(&guest.package, Some(id))
                    .chain(
                        self.command_bindings(&guest.package)
                            .filter(move |(_, binding)| binding.id == id),
                    )
                    .map(move |(entry, binding)| {
                        (
                            format!("{}#{entry}", guest.package.id),
                            Consumer { guest_enabled: guest.enabled, binding },
                        )
                    })
            })
            .collect()
    }
}

pub(super) fn official_web_engine() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Electron",
        "linux" => "WebKitGTK",
        "macos" => "WebKit",
        _ => "unsupported",
    }
}

/// Installed components are separate from saved activation and selection.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum WebDeploymentSource {
    #[cfg(windows)]
    ManagedArchive,
    System,
    Unsupported,
}

#[derive(Serialize)]
pub(super) struct OfficialWebOffer {
    pub version: &'static str,
    pub arch: &'static str,
    pub installed: bool,
    pub retirement_pending: bool,
    pub download_bytes: u64,
    pub installed_bytes: u64,
    pub download_url: String,
}

#[derive(Serialize)]
pub(super) struct OfficialWebDeployment {
    pub engine: &'static str,
    pub source: WebDeploymentSource,
    pub selected: Option<String>,
    pub previous: Option<String>,
    pub preferred: Option<&'static str>,
    pub releases: Vec<OfficialWebOffer>,
}

impl OfficialWebDeployment {
    pub(super) fn selected_offer(&self) -> Option<&OfficialWebOffer> {
        self.releases
            .iter()
            .find(|offer| Some(offer.version) == self.selected.as_deref())
    }
}

pub(super) fn official_web_deployment(
    inventory: &std::path::Path,
    settings: &super::manifest::OfficialWebSettings,
) -> OfficialWebDeployment {
    #[cfg(windows)]
    {
        let releases = super::official_web_windows::releases();
        OfficialWebDeployment {
            engine: official_web_engine(),
            source: if releases.is_empty() {
                WebDeploymentSource::Unsupported
            } else {
                WebDeploymentSource::ManagedArchive
            },
            selected: official_web_version(settings).map(str::to_owned),
            previous: settings.previous.clone(),
            preferred: releases.first().map(|r| r.version),
            releases: releases
                .iter()
                .map(|r| OfficialWebOffer {
                    version: r.version,
                    arch: r.arch,
                    installed: super::official_web_windows::installed(inventory, Some(r.version)),
                    retirement_pending: super::official_web_windows::retirement_pending(
                        inventory, r.version,
                    ),
                    download_bytes: r.archive_bytes,
                    installed_bytes: r.expanded_bytes,
                    download_url: r.url(),
                })
                .collect(),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (inventory, settings);
        OfficialWebDeployment {
            engine: official_web_engine(),
            source: if cfg!(any(target_os = "macos", target_os = "linux")) {
                WebDeploymentSource::System
            } else {
                WebDeploymentSource::Unsupported
            },
            selected: None,
            previous: None,
            preferred: None,
            releases: Vec::new(),
        }
    }
}

pub(super) fn official_web_version(
    settings: &super::manifest::OfficialWebSettings,
) -> Option<&str> {
    #[cfg(windows)]
    {
        settings
            .selected
            .as_deref()
            .or_else(|| super::official_web_windows::release(None).map(|r| r.version))
    }
    #[cfg(not(windows))]
    {
        let _ = settings;
        None
    }
}

pub(super) fn official_web_supported(version: &str) -> bool {
    #[cfg(windows)]
    {
        super::official_web_windows::release(Some(version)).is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = version;
        false
    }
}
