//! Discovery is metadata-only. The enclosing verified artifact owns the
//! provider ID, publisher and revision. No manifest supplies a trusted role,
//! executable path or launch policy.
use super::manifest::{package_id, segment, Package, Permission, Window};
use super::{query::Readout, runtime_images::LaunchImage, storage, Snapshot};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

const PROVIDER_PROTOCOL: u32 = 1;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    service: String,
    protocols: Vec<u32>,
    workers: Vec<Worker>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Worker {
    pub os: String,
    pub arch: String,
    pub blake3: String,
}

pub(super) const MAX_IMAGE: u64 = 512 * 1024 * 1024;

pub(super) fn image_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Worker {
    /// Compare the bytes selected by the user with this signed target.
    /// This receipt cannot authorize a later open or a native launch.
    pub(super) fn verify_file(&self, path: &std::path::Path) -> Result<u64> {
        let mut digest = blake3::Hasher::new();
        let bytes = super::storage::copy_bounded(path, MAX_IMAGE, &mut digest)?;
        ensure!(bytes > 0, "empty worker image");
        ensure!(
            digest.finalize().to_string() == self.blake3,
            "worker digest mismatch"
        );
        Ok(bytes)
    }
}

#[derive(Serialize)]
pub(super) struct Inspection<'a> {
    pub service: &'a str,
    pub protocol: Option<u32>,
    pub worker: Option<&'a Worker>,
    pub launch: Blocker,
}

impl Declaration {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(segment(&self.service), "invalid runtime service");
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
        }
        Ok(())
    }

    pub(super) fn inspect(&self) -> Inspection<'_> {
        // A matching target is a candidate. Actual image integrity, OS
        // confinement and protocol readiness are checked on each launch.
        let protocol = self.protocols.contains(&PROVIDER_PROTOCOL).then_some(PROVIDER_PROTOCOL);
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
        Inspection { service: &self.service, protocol, worker, launch }
    }
}

// Optional at the package boundary, mandatory for the specific entry. A
// provider pin is never satisfied by the in-host renderer or by an alias.
#[derive(Clone, Serialize, Deserialize)]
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
            "invalid window provider"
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
    UnsupportedTarget,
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
            Self::UnsupportedTarget => "extension-runtime-target",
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
    Official(Publication),
    Native(NativeBinding),
}

impl WebProvider {
    pub(super) fn authorize(&self) -> Result<()> {
        match self {
            Self::Official(publication) => publication.authorize(),
            Self::Native(binding) => binding.authorize(),
        }
    }
}

/// An owned, exact publication and provider target, resolved by the
/// workbench. Each mounted guest window starts its own private instance.
/// No worker path or authority can be selected by incoming IPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NativeBinding {
    publication: Publication,
    provider: String,
    revision: u32,
    publisher: String,
    guest: String,
    window: String,
    worker: Worker,
}

impl NativeBinding {
    pub(super) fn authorize(&self) -> Result<()> {
        // Admission checks the exact reviewed publication without holding
        // its writer lock across blocking provider IPC.
        self.publication.authorize()
    }

    pub(super) fn materialize(&self) -> Result<LaunchImage> {
        let (inventory, source) = storage::load_base(&self.publication.path)?;
        ensure!(
            source == self.publication.source,
            "runtime provider publication changed"
        );
        let mut snapshot = Snapshot::compile(inventory)?;
        snapshot.source = source;
        snapshot.publication_path = Some(self.publication.path.clone());
        let guest = snapshot.active_package(&self.guest).context("runtime guest not active")?;
        let window = guest
            .package
            .windows
            .iter()
            .find(|w| w.id == self.window)
            .context("runtime window missing")?;
        ensure!(
            snapshot.native_binding(&guest.package, window).as_ref() == Some(self),
            "runtime binding changed"
        );
        super::runtime_images::materialize(
            &self.publication.path,
            source,
            &snapshot.inventory,
            &self.worker,
        )
    }

    pub(super) fn spawn(
        &self,
        lease: &LaunchImage,
    ) -> Result<mondrian_extension_runtime::Worker<impl mondrian_extension_runtime::Process + use<>>>
    {
        lease.spawn(self.publication.source)
    }
}

#[derive(Serialize)]
pub(super) struct Binding<'a> {
    pub id: &'a str,
    pub minimum: Option<u32>,
    pub publisher: Option<&'a str>,
    pub official: bool,
    pub revision: Option<u32>,
    pub selection_fields: &'a [Readout],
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
        let selection_fields = w.web.as_ref()?.selection_fields();
        let Some(pin) = &w.provider else {
            return Some(Binding {
                id: OFFICIAL_WEB_ID,
                minimum: None,
                publisher: None,
                official: true,
                revision: None,
                selection_fields,
                actual_publisher: None,
                launch: self.official_web_launch(),
            });
        };
        let target = self.inventory.find(&pin.id);
        let actual_publisher = target.and_then(|t| t.package.publisher());
        let revision = target.map(|t| t.package.revision);
        let launch = match target {
            None => Blocker::MissingProvider,
            Some(_) if actual_publisher != Some(pin.publisher.as_str()) => {
                Blocker::PublisherMismatch
            }
            Some(t) if t.package.revision < pin.minimum => Blocker::RevisionTooOld,
            Some(t) => match &t.package.runtime_provider {
                Some(r) if r.service == "web-ui" => {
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
        Some(Binding {
            id: &pin.id,
            minimum: Some(pin.minimum),
            publisher: Some(&pin.publisher),
            official: false,
            revision,
            selection_fields,
            actual_publisher,
            launch,
        })
    }

    pub(super) fn official_web_launch(&self) -> Blocker {
        if self.inventory.web_provider_disabled {
            Blocker::Disabled
        } else if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            Blocker::ReadyToLaunch
        } else {
            Blocker::IsolationUnavailable
        }
    }

    pub(super) fn window_available(&self, w: &Window) -> bool {
        if w.web.is_none() {
            return true;
        }
        self.web_binding(w).is_some_and(|b| b.launch == Blocker::ReadyToLaunch)
            && (w.provider.is_none()
                || self.publication_path.is_some()
                    && matches!(self.source, storage::Source::File(_)))
    }

    pub(super) fn web_provider(&self, p: &Package, w: &Window) -> Option<WebProvider> {
        w.web.as_ref()?;
        if !self.window_available(w) {
            return None;
        }
        if w.provider.is_some() {
            self.native_binding(p, w).map(WebProvider::Native)
        } else {
            Publication::from_snapshot(self).map(WebProvider::Official)
        }
    }

    pub(super) fn native_binding(&self, p: &Package, w: &Window) -> Option<NativeBinding> {
        let pin = w.provider.as_ref()?;
        let binding = self.web_binding(w)?;
        if !self.window_available(w) {
            return None;
        }
        let target = self.inventory.find(&pin.id)?;
        let worker = target.package.runtime_provider.as_ref()?.inspect().worker?;
        Some(NativeBinding {
            publication: Publication::from_snapshot(self)?,
            provider: pin.id.clone(),
            revision: binding.revision?,
            publisher: binding.actual_publisher?.to_owned(),
            guest: p.id.clone(),
            window: w.id.clone(),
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

    // This is a review-time query, not an activation dependency or a grant.
    pub(super) fn runtime_consumers<'a>(&'a self, id: &'a str) -> BTreeMap<String, Consumer<'a>> {
        self.inventory
            .packages
            .iter()
            .flat_map(|guest| {
                self.web_bindings(&guest.package, Some(id)).map(move |(window, binding)| {
                    (
                        format!("{}#{window}", guest.package.id),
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

/// Deployment and activation are separate: this reports the component
/// source and cost, while the saved inventory owns each enable decision.
#[derive(Serialize)]
pub(super) struct OfficialWebDeployment {
    pub engine: &'static str,
    pub source: &'static str,
    pub version: Option<&'static str>,
    pub arch: Option<&'static str>,
    pub installed: Option<bool>,
    pub download_bytes: Option<u64>,
    pub installed_bytes: Option<u64>,
    pub download_url: Option<String>,
}

pub(super) fn official_web_deployment(inventory: &std::path::Path) -> OfficialWebDeployment {
    #[cfg(windows)]
    if let Some(release) = super::official_web_windows::release() {
        return OfficialWebDeployment {
            engine: official_web_engine(),
            source: "managed_archive",
            version: Some(release.version),
            arch: Some(release.arch),
            installed: Some(super::official_web_windows::installed(inventory)),
            download_bytes: Some(release.archive_bytes),
            installed_bytes: Some(release.expanded_bytes),
            download_url: Some(release.url()),
        };
    }
    let _ = inventory;
    OfficialWebDeployment {
        engine: official_web_engine(),
        source: if cfg!(any(target_os = "macos", target_os = "linux")) {
            "system"
        } else {
            "unsupported"
        },
        version: None,
        arch: None,
        installed: None,
        download_bytes: None,
        installed_bytes: None,
        download_url: None,
    }
}
