//! Bounded file observations owned by the existing asset-thumbnail worker.
//! The UI observes the last completed open-file revision, never a synchronous
//! filesystem probe. Decode still checks its own requested exact revision.
use mondrian_assets::AssetRecord;
use mondrian_core::AssetId;
use mondrian_media::{
    MediaFileFingerprint, ProxyColorContract, ProxyConfig, ProxyGenerator, ProxyStatus,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const REOBSERVE_AFTER: Duration = Duration::from_secs(3);

/// Last completed presentation-only file observation for an asset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AssetFileStatus {
    #[default]
    Unobserved,
    Present(MediaFileFingerprint),
    Missing,
    Unavailable(String),
    WorkerUnavailable,
}

/// Readiness against the same exact source and color contract used by Preview.
/// This is a presentation observation, and cannot admit execution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AssetProxyStatus {
    #[default]
    NotRequested,
    Checking,
    Ready,
    Missing,
    Stale,
    Unavailable(String),
}

/// Current author intent and the conditions under which a proxy can be used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AssetProxyRequest {
    #[default]
    NotRequested,
    Check {
        config: Arc<ProxyConfig>,
        color: ProxyColorContract,
        // A terminal publication makes an otherwise current observation due.
        terminal_sequence: u64,
    },
    Unavailable(String),
}

impl AssetProxyRequest {
    fn initial_status(&self) -> AssetProxyStatus {
        match self {
            Self::NotRequested => AssetProxyStatus::NotRequested,
            Self::Check { .. } => AssetProxyStatus::Checking,
            Self::Unavailable(detail) => AssetProxyStatus::Unavailable(detail.clone()),
        }
    }
}

/// Demand is scoped to the browser folder. No project state is owned here.
pub struct AssetSourceDemand<'a> {
    pub asset: &'a AssetRecord,
    pub proxy: AssetProxyRequest,
}

#[derive(Debug)]
pub(super) struct SourceObservationJob {
    pub(super) asset_id: AssetId,
    pub(super) path: PathBuf,
    ticket: u64,
    proxy: AssetProxyRequest,
}

#[derive(Debug)]
pub(super) struct SourceObservationResult {
    pub(super) asset_id: AssetId,
    pub(super) path: PathBuf,
    ticket: u64,
    pub(super) status: AssetFileStatus,
    proxy_status: AssetProxyStatus,
}

struct Entry {
    path: PathBuf,
    status: AssetFileStatus,
    proxy: AssetProxyRequest,
    proxy_status: AssetProxyStatus,
    completed: Option<Instant>,
    pending: Option<u64>,
}

#[derive(Default)]
pub(super) struct SourceObservations {
    entries: HashMap<AssetId, Entry>,
    queued: VecDeque<(AssetId, u64)>,
    next_ticket: u64,
    next_refresh: Option<Instant>,
}

impl SourceObservations {
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.queued.clear();
        self.next_refresh = None;
    }

    pub(super) fn reconcile(&mut self, demands: &[AssetSourceDemand<'_>], now: Instant) {
        let visible = demands
            .iter()
            .filter_map(|demand| Some((demand.asset.id, demand.asset.file_path()?)))
            .collect::<HashMap<_, _>>();
        self.entries
            .retain(|id, entry| visible.get(id).is_some_and(|path| *path == entry.path));
        self.queued.retain(|(id, ticket)| {
            self.entries.get(id).is_some_and(|entry| entry.pending == Some(*ticket))
        });
        // Queue unknown and expired observations in the presented Asset order.
        // A large folder eventually drains; it cannot repeatedly starve an
        // unobserved item behind newly refreshed observations.
        for demand in demands {
            if let Some(path) = demand.asset.file_path() {
                self.observe_demand(demand.asset.id, path, Some(&demand.proxy), now);
            }
        }
    }

    pub(super) fn observe(&mut self, id: AssetId, path: &Path, now: Instant) -> AssetFileStatus {
        self.observe_demand(id, path, None, now)
    }

    fn observe_demand(
        &mut self,
        id: AssetId,
        path: &Path,
        proxy: Option<&AssetProxyRequest>,
        now: Instant,
    ) -> AssetFileStatus {
        let entry = self.entries.entry(id).or_insert_with(|| Entry {
            path: path.to_owned(),
            status: AssetFileStatus::Unobserved,
            proxy: AssetProxyRequest::NotRequested,
            proxy_status: AssetProxyStatus::NotRequested,
            completed: None,
            pending: None,
        });
        if entry.path != path {
            entry.path = path.to_owned();
            entry.status = AssetFileStatus::Unobserved;
            entry.proxy = AssetProxyRequest::NotRequested;
            entry.proxy_status = AssetProxyStatus::NotRequested;
            entry.completed = None;
            entry.pending = None;
        }
        if let Some(proxy) = proxy
            && entry.proxy != *proxy
        {
            entry.proxy = proxy.clone();
            entry.proxy_status = proxy.initial_status();
            entry.completed = None;
            entry.pending = None;
        }
        Self::schedule_due(id, entry, &mut self.next_ticket, &mut self.queued, now);
        entry.status.clone()
    }

    // Periodic refresh permits recovery after a removable or network source
    // returns without requiring an unrelated author edit or folder change.
    pub(super) fn refresh_due(&mut self, now: Instant) {
        if self.entries.is_empty() || self.next_refresh.is_some_and(|next| now < next) {
            return;
        }
        self.next_refresh = Some(now + REOBSERVE_AFTER);
        for (&id, entry) in &mut self.entries {
            Self::schedule_due(id, entry, &mut self.next_ticket, &mut self.queued, now);
        }
    }

    fn schedule_due(
        id: AssetId,
        entry: &mut Entry,
        next_ticket: &mut u64,
        queued: &mut VecDeque<(AssetId, u64)>,
        now: Instant,
    ) {
        if entry.pending.is_none()
            && entry
                .completed
                .is_none_or(|completed| now.saturating_duration_since(completed) >= REOBSERVE_AFTER)
        {
            *next_ticket = next_ticket.wrapping_add(1);
            entry.pending = Some(*next_ticket);
            queued.push_back((id, *next_ticket));
        }
    }

    pub(super) fn proxy_status(&self, asset: &AssetRecord) -> AssetProxyStatus {
        self.entries
            .get(&asset.id)
            .filter(|entry| asset.file_path().is_some_and(|path| path == entry.path))
            .map_or(AssetProxyStatus::NotRequested, |entry| {
                entry.proxy_status.clone()
            })
    }

    pub(super) fn next_job(&mut self) -> Option<SourceObservationJob> {
        while let Some((asset_id, ticket)) = self.queued.pop_front() {
            if let Some(entry) = self.entries.get(&asset_id)
                && entry.pending == Some(ticket)
            {
                return Some(SourceObservationJob {
                    asset_id,
                    path: entry.path.clone(),
                    ticket,
                    proxy: entry.proxy.clone(),
                });
            }
        }
        None
    }

    pub(super) fn requeue(&mut self, job: SourceObservationJob) {
        self.queued.push_front((job.asset_id, job.ticket));
    }

    pub(super) fn publish(&mut self, result: SourceObservationResult, now: Instant) -> bool {
        let Some(entry) = self.entries.get_mut(&result.asset_id) else {
            return false;
        };
        if entry.pending != Some(result.ticket) || entry.path != result.path {
            return false;
        }
        entry.pending = None;
        entry.completed = Some(now);
        let changed = entry.status != result.status || entry.proxy_status != result.proxy_status;
        entry.status = result.status;
        entry.proxy_status = result.proxy_status;
        changed
    }

    pub(super) fn pending_count(&self) -> usize {
        self.entries.values().filter(|entry| entry.pending.is_some()).count()
    }

    pub(super) fn disconnected(&mut self, job: SourceObservationJob, now: Instant) -> bool {
        let proxy_status = match job.proxy {
            AssetProxyRequest::Check { .. } => {
                AssetProxyStatus::Unavailable("asset worker unavailable".into())
            }
            _ => job.proxy.initial_status(),
        };
        self.publish(
            SourceObservationResult {
                asset_id: job.asset_id,
                path: job.path,
                ticket: job.ticket,
                status: AssetFileStatus::WorkerUnavailable,
                proxy_status,
            },
            now,
        )
    }
}

pub(super) fn inspect(job: SourceObservationJob) -> SourceObservationResult {
    // Open one object and bind the reusable revision to that same handle.
    let status = match std::fs::File::open(&job.path) {
        Ok(file) => match file.metadata() {
            Ok(metadata) if metadata.is_file() => {
                AssetFileStatus::Present(MediaFileFingerprint::capture_open_file(&file))
            }
            Ok(_) => AssetFileStatus::Unavailable("media source is not a regular file".to_owned()),
            Err(error) => AssetFileStatus::Unavailable(error.to_string()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AssetFileStatus::Missing,
        Err(error) => AssetFileStatus::Unavailable(error.to_string()),
    };
    let proxy_status = match (&job.proxy, &status) {
        (AssetProxyRequest::Check { config, color, .. }, AssetFileStatus::Present(fingerprint)) => {
            match ProxyGenerator::new(config.as_ref().clone()).proxy_status_for_source_fingerprint(
                &job.path,
                *fingerprint,
                *color,
            ) {
                Ok(ProxyStatus::Fresh) => AssetProxyStatus::Ready,
                Ok(ProxyStatus::Missing) => AssetProxyStatus::Missing,
                Ok(ProxyStatus::Stale) => AssetProxyStatus::Stale,
                Err(error) => AssetProxyStatus::Unavailable(error.to_string()),
            }
        }
        _ => job.proxy.initial_status(),
    };
    SourceObservationResult {
        asset_id: job.asset_id,
        path: job.path,
        ticket: job.ticket,
        status,
        proxy_status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_observation_cannot_replace_relinked_or_retired_source() {
        let mut sources = SourceObservations::default();
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("original");
        let replacement = temp.path().join("replacement");
        std::fs::write(&replacement, b"new media").unwrap();
        let id = AssetId::new();
        let now = Instant::now();
        assert_eq!(
            sources.observe(id, &original, now),
            AssetFileStatus::Unobserved
        );
        let obsolete = sources.next_job().unwrap();
        assert_eq!(
            sources.observe(id, &replacement, now),
            AssetFileStatus::Unobserved
        );
        let current = sources.next_job().unwrap();
        assert!(!sources.publish(inspect(obsolete), now));
        assert!(sources.publish(inspect(current), now));
        let AssetFileStatus::Present(fingerprint) = sources.observe(id, &replacement, now) else {
            panic!("replacement not observed");
        };
        assert_eq!(fingerprint, MediaFileFingerprint::capture(&replacement));
        let future = now + REOBSERVE_AFTER;
        sources.observe(id, &replacement, future);
        let pending = sources.next_job().unwrap();
        sources.clear();
        assert_eq!(sources.pending_count(), 0);
        assert!(!sources.publish(inspect(pending), future));
    }
}
