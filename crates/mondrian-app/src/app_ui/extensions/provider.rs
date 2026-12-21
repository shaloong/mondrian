//! Discovery is metadata-only. The enclosing verified artifact owns the
//! provider ID, publisher and revision. No manifest supplies a trusted role,
//! executable path or launch policy.
use super::manifest::segment;
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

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

#[derive(Serialize)]
pub(super) struct Inspection<'a> {
    pub service: &'a str,
    protocol: Option<u32>,
    pub worker: Option<&'a Worker>,
    launch: &'static str,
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
            "unsupported_protocol"
        } else if worker.is_none() {
            "unsupported_target"
        } else {
            "isolation_unavailable"
        };
        Inspection { service: &self.service, protocol, worker, launch }
    }
}
