use super::*;
use mondrian_playback::PlaybackEpoch;
use parking_lot::{Condvar, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Clone, Copy)]
pub(super) enum AudioPreparationTarget {
    Seek {
        epoch: PlaybackEpoch,
        anchor: AudioSamplePosition,
    },
    Authoring {
        epoch: PlaybackEpoch,
        media_generation: u64,
    },
}

impl AudioPreparationTarget {
    pub(super) fn epoch(self) -> PlaybackEpoch {
        match self {
            Self::Seek { epoch, .. } | Self::Authoring { epoch, .. } => epoch,
        }
    }

    fn action(self) -> &'static str {
        match self {
            Self::Seek { .. } => "seek",
            Self::Authoring { .. } => "audio_author_reconcile",
        }
    }
}

pub(super) struct AudioPreparationBinding {
    pub(super) target: AudioPreparationTarget,
    // A build can outlive retargeting, and two author edits can share one epoch.
    build: Arc<()>,
    session: AuthoringSessionId,
    author_generation: u64,
    sequence: SequenceId,
    library: Arc<AssetLibrary>,
    library_revision: u64,
    resolver: Arc<dyn AudioProcessorResolver>,
    cache: Arc<AudioSourceCache>,
    grant: mondrian_audio::AudioRuntimeResourceGrant,
    audition: mondrian_audio::AudioAuditionOverlay,
    sample_rate: u32,
    output_layout: AudioChannelLayout,
    chunk_frames: usize,
}

impl AudioPreparationBinding {
    pub(super) fn new(
        request: &TimelineAudioPreparation,
        target: AudioPreparationTarget,
    ) -> mondrian_core::Result<Self> {
        Ok(Self {
            target,
            build: Arc::new(()),
            session: request.authoring_session_id,
            author_generation: request.author.generation().get(),
            sequence: request.sequence.id,
            library_revision: request
                .library
                .database_revision()
                .map_err(|error| transport_action_error(target.action(), error))?,
            library: Arc::clone(&request.library),
            resolver: Arc::clone(&request.processor_resolver),
            cache: Arc::clone(&request.source_cache),
            grant: request.runtime_grant,
            audition: request.audition.clone(),
            sample_rate: request.sample_rate,
            output_layout: request.output_layout,
            chunk_frames: request.max_block_frames,
        })
    }

    pub(super) fn matches(&self, state: &AppState) -> mondrian_core::Result<bool> {
        let Some(sequence) = state.active_sequence() else {
            return Ok(false);
        };
        if state.authoring_session_id() != Some(self.session)
            || state.project_author_generation() != self.author_generation
            || sequence.id != self.sequence
            || state.audio_sample_rate != self.sample_rate
            || state.audio_playback.output_layout() != Some(self.output_layout)
            || state.audio_playback.render_chunk_frames() != Some(self.chunk_frames)
            || state.execution_resources.decision().audio.runtime_grant != self.grant
            || state.audio_monitoring.audition_overlay(self.session, sequence) != self.audition
            || !Arc::ptr_eq(&state.audio_processor_resolver, &self.resolver)
            || !Arc::ptr_eq(&state.audio_source_cache, &self.cache)
            || !state
                .asset_library_handle()
                .is_some_and(|library| Arc::ptr_eq(&library, &self.library))
        {
            return Ok(false);
        }
        self.library
            .database_revision()
            .map(|revision| revision == self.library_revision)
            .map_err(|error| transport_action_error(self.target.action(), error))
    }
}

type PreparedSource = mondrian_core::Result<(
    Option<PreparedTimelineAudioSource>,
    AudioPlaybackAuthorBinding,
)>;

struct Work {
    build: Arc<()>,
    preparation: TimelineAudioPreparation,
    library_revision: u64,
    action: &'static str,
}

#[derive(Default)]
struct Queue {
    latest: Option<Arc<()>>,
    request: Option<Work>,
    result: Option<(Arc<()>, PreparedSource)>,
    shutdown: bool,
}

impl Queue {
    fn is_current(&self, build: &Arc<()>) -> bool {
        self.latest.as_ref().is_some_and(|latest| Arc::ptr_eq(latest, build))
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

/// One running preparation, one replaceable request and one result. A stale
/// result stays with the worker so superseding a request cannot block App on
/// native destruction.
#[derive(Default)]
pub(in crate::app) struct AudioSourcePreparation {
    shared: Option<Arc<Shared>>,
    worker: Option<JoinHandle<()>>,
    pub(super) binding: Option<AudioPreparationBinding>,
}

impl AudioSourcePreparation {
    pub(in crate::app) fn is_pending(&self) -> bool {
        self.binding.is_some()
    }

    pub(super) fn is_pending_seek(&self) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|binding| matches!(binding.target, AudioPreparationTarget::Seek { .. }))
    }

    pub(super) fn start(&mut self) -> mondrian_core::Result<()> {
        if self.worker.is_none() {
            let shared = Arc::new(Shared::default());
            let worker_shared = Arc::clone(&shared);
            let worker = thread::Builder::new()
                .name("mondrian-audio-prepare".into())
                .spawn(move || run(worker_shared))
                .map_err(|error| transport_action_error("audio_source_preparation", error))?;
            self.shared = Some(shared);
            self.worker = Some(worker);
        }
        Ok(())
    }

    pub(super) fn submit(
        &mut self,
        binding: AudioPreparationBinding,
        request: TimelineAudioPreparation,
    ) {
        let shared = self.shared.as_ref().expect("preparation worker started");
        let mut queue = shared.queue.lock();
        queue.latest = Some(Arc::clone(&binding.build));
        let replaced = queue.request.replace(Work {
            build: Arc::clone(&binding.build),
            preparation: request,
            library_revision: binding.library_revision,
            action: binding.target.action(),
        });
        self.binding = Some(binding);
        shared.changed.notify_one();
        drop(queue);
        drop(replaced);
    }

    /// The unentered build is position-independent. Only its App publication target changes.
    pub(super) fn retarget_seek(&mut self, epoch: PlaybackEpoch, anchor: AudioSamplePosition) {
        let binding = self.binding.as_mut().expect("retargeted preparation remains pending");
        binding.target = AudioPreparationTarget::Seek { epoch, anchor };
    }

    pub(super) fn ready(&self) -> bool {
        let Some(binding) = &self.binding else {
            return false;
        };
        self.shared.as_ref().is_some_and(|shared| {
            shared
                .queue
                .lock()
                .result
                .as_ref()
                .is_some_and(|(actual, _)| Arc::ptr_eq(actual, &binding.build))
        })
    }

    pub(super) fn take(&mut self) -> Option<PreparedSource> {
        let build = &self.binding.as_ref()?.build;
        let shared = self.shared.as_ref()?;
        let mut queue = shared.queue.lock();
        if !queue.is_current(build) || !Arc::ptr_eq(&queue.result.as_ref()?.0, build) {
            return None;
        }
        self.binding = None;
        queue.latest = None;
        queue.result.take().map(|(_, result)| result)
    }

    pub(super) fn cancel(&mut self) {
        self.binding = None;
        if let Some(shared) = &self.shared {
            let mut queue = shared.queue.lock();
            queue.latest = None;
            let request = queue.request.take();
            shared.changed.notify_one();
            drop(queue);
            drop(request);
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.cancel();
        if let Some(shared) = self.shared.take() {
            shared.queue.lock().shutdown = true;
            shared.changed.notify_one();
        }
    }

    pub(super) fn finish_until(&mut self, deadline: Instant) -> bool {
        self.shutdown();
        let mut workers = self.worker.take().into_iter().collect::<Vec<_>>();
        let result = super::super::endurance_shutdown::join_workers_until(&mut workers, deadline);
        result.all_workers_returned_normally()
    }
}

impl Drop for AudioSourcePreparation {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run(shared: Arc<Shared>) {
    loop {
        let mut queue = shared.queue.lock();
        if queue.result.as_ref().is_some_and(|(build, _)| !queue.is_current(build)) {
            let stale = queue.result.take();
            drop(queue);
            drop(stale);
            continue;
        }
        if queue.shutdown {
            return;
        }
        let Some(Work {
            build,
            preparation: request,
            library_revision,
            action,
        }) = queue.request.take()
        else {
            shared.changed.wait(&mut queue);
            continue;
        };
        drop(queue);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let closure = compile_audio_author_closure(
                &request.sequence,
                &request.sequences,
                request.audition.clone(),
            )?;
            let binding = AudioPlaybackAuthorBinding {
                session_id: request.authoring_session_id,
                root_sequence_id: request.sequence.id,
                asset_library_revision: (!closure.media_components().is_empty())
                    .then_some(library_revision),
                closure,
                sample_rate: request.sample_rate,
            };
            Ok((request.prepare(action)?, binding))
        }))
        .unwrap_or_else(|_| {
            Err(transport_action_error(
                action,
                "audio preparation worker panicked",
            ))
        });
        let mut queue = shared.queue.lock();
        if queue.is_current(&build) && !queue.shutdown {
            queue.result = Some((build, result));
        }
        // Drop an overtaken result after releasing the queue.
        drop(queue);
    }
}
