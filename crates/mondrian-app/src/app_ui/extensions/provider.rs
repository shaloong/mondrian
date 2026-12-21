//! Discovery is metadata-only. The enclosing verified artifact owns the
//! provider ID, publisher and revision. No manifest supplies a trusted role,
//! executable path or launch policy.
use super::manifest::{package_id, segment, Package, Permission, Window};
use super::{query::Readout, Snapshot};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const PROVIDER_PROTOCOL: u32 = 1;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Declaration {
    service: String,
    protocols: Vec<u32>,
    workers: Vec<Worker>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Worker {
    pub os: String,
    pub arch: String,
    pub blake3: String,
}

impl Worker {
    /// Compare the bytes selected by the user with this signed target.
    /// This receipt cannot authorize a later open or a native launch.
    pub(super) fn verify_file(&self, path: &std::path::Path) -> Result<u64> {
        const MAX_IMAGE: u64 = 512 * 1024 * 1024;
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
    protocol: Option<u32>,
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
            ensure!(
                worker.blake3.len() == 64
                    && worker
                        .blake3
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
                "invalid worker digest"
            );
        }
        Ok(())
    }

    pub(super) fn inspect(&self) -> Inspection<'_> {
        // Registration is not executable admission. No native provider
        // target is launchable until its confined loader is qualified.
        let protocol = self.protocols.contains(&PROVIDER_PROTOCOL).then_some(PROVIDER_PROTOCOL);
        let worker = self
            .workers
            .iter()
            .find(|w| w.os == std::env::consts::OS && w.arch == std::env::consts::ARCH);
        let launch = if protocol.is_none() {
            Blocker::UnsupportedProtocol
        } else if worker.is_none() {
            Blocker::UnsupportedTarget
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
            package_id(&self.id) && self.id != guest && self.minimum > 0,
            "invalid window provider"
        );
        super::artifact::publisher_key(&self.publisher)?;
        Ok(())
    }
}

impl Window {
    // Only host-owned windows may reach the existing dock projection.
    // An admitted external instance will require a separate execution route.
    pub(super) fn hosted(&self) -> bool {
        self.provider.is_none()
    }
}

#[derive(Serialize)]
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
        }
    }
}

#[derive(Serialize)]
pub(super) struct Binding<'a> {
    #[serde(flatten)]
    pub pin: &'a Requirement,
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
    // Both sides of review use the proposed inventory, even when removal
    // leaves the windows installed but the target no longer exists.
    fn web_bindings<'a>(
        &'a self,
        p: &'a Package,
        provider: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, Binding<'a>)> {
        p.windows.iter().filter_map(move |w| {
            let pin = w.provider.as_ref()?;
            if provider.is_some_and(|id| id != pin.id) {
                return None;
            }
            let selection_fields = w.web.as_ref()?.selection_fields();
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
            Some((
                w.id.as_str(),
                Binding {
                    pin,
                    revision,
                    selection_fields,
                    actual_publisher,
                    launch,
                },
            ))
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
