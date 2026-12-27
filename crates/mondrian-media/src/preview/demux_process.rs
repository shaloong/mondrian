//! Recoverable parent-side boundary for one Preview demux session.
//!
//! The helper owns one source and every `AVFormatContext` operation. The
//! parent retains codec and GPU state, pulls at most one packet per command,
//! and can recover a blocked format call by terminating and reaping exactly
//! this process.

use super::demux_protocol::{
    read_message, read_protocol_preamble, write_worker_command, write_worker_request,
    DemuxOpenPhase, DemuxProtocolMessage, DemuxStreamContract, DemuxWorkerCommand,
};
use super::execution_progress::{
    PreviewDecodeExecutionObserver, PreviewIsolatedDemuxSessionEvidence,
    PreviewIsolatedDemuxTermination,
};
use super::MediaFileFingerprint;
use crate::FfmpegChild as Child;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const IPC_POLL_INTERVAL: Duration = Duration::from_micros(250);
const IPC_QUEUE_CAPACITY: usize = 1;
const MAX_STDERR_EVIDENCE_BYTES: usize = 64 * 1024;
// Closing a large local MP4 can spend hundreds of milliseconds releasing the
// Windows FFmpeg/CRT file stack after the helper has acknowledged Close. Keep
// this bounded, but leave enough time to observe the native process exit and
// join both pipe readers before escalating to forced termination.
const CLEAN_CLOSE_GRACE: Duration = Duration::from_secs(2);

static NEXT_LAUNCH_NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub(super) struct PreviewDemuxWorkerConfig {
    executable: PathBuf,
    execution_observer: PreviewDecodeExecutionObserver,
}

impl PreviewDemuxWorkerConfig {
    pub(super) fn new(
        executable: PathBuf,
        execution_observer: PreviewDecodeExecutionObserver,
    ) -> Self {
        Self { executable, execution_observer }
    }
}

pub(super) struct IsolatedDemuxOpen {
    pub source: IsolatedDemuxSession,
    pub stream: DemuxStreamContract,
}

pub(super) enum IsolatedDemuxSeek {
    Complete,
    Unavailable(i32),
    Canceled,
}

pub(super) enum IsolatedDemuxRead {
    Packet(ffmpeg_next::Packet),
    End,
    Canceled,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum IsolatedDemuxOpenError {
    #[error("Preview demux open was canceled")]
    Canceled,
    #[error("{0}")]
    Failed(String),
    #[error("{operation}: {source}; cleanup={cleanup:?}")]
    ExecutionResourceUnavailable {
        operation: &'static str,
        #[source]
        source: io::Error,
        cleanup: Option<String>,
    },
}

fn isolated_demux_spawn_error(
    operation: &'static str,
    failure_context: String,
    source: io::Error,
) -> IsolatedDemuxOpenError {
    match source.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::OutOfMemory => {
            IsolatedDemuxOpenError::ExecutionResourceUnavailable {
                operation,
                source,
                cleanup: None,
            }
        }
        _ => IsolatedDemuxOpenError::Failed(format!("{failure_context}: {source}")),
    }
}

/// A reusable, one-source demux process with one command in flight.
pub(super) struct IsolatedDemuxSession {
    child: Child,
    stdin: Option<ChildStdin>,
    messages: Option<Receiver<io::Result<DemuxProtocolMessage>>>,
    protocol_reader: Option<JoinHandle<()>>,
    stderr_reader: Option<JoinHandle<Vec<u8>>>,
    lifecycle: PreviewIsolatedDemuxSessionEvidence,
    next_command_id: u64,
    poisoned: bool,
    stderr_evidence: Vec<u8>,
    cleanup_deadline: Option<Instant>,
    cleanup_receipt: Option<crate::SupervisedProcessCleanupReceipt>,
}

impl IsolatedDemuxSession {
    pub(super) fn open(
        config: &PreviewDemuxWorkerConfig,
        path: &Path,
        source_revision: MediaFileFingerprint,
        video_stream_index: Option<u32>,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
        on_open_phase: &mut dyn FnMut(DemuxOpenPhase),
    ) -> Result<IsolatedDemuxOpen, IsolatedDemuxOpenError> {
        if should_cancel() {
            return Err(IsolatedDemuxOpenError::Canceled);
        }
        let nonce = launch_nonce();
        let mut command = crate::media_helper_command(&config.executable).map_err(|error| {
            IsolatedDemuxOpenError::Failed(format!("admit Preview demux worker: {error}"))
        })?;
        command
            .arg("--internal-demux-worker-v2")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.hide_window();
        let child = command.spawn().map_err(|error| {
            isolated_demux_spawn_error(
                "start Preview demux worker process",
                format!("start Preview demux worker {}", config.executable.display()),
                error,
            )
        })?;
        let lifecycle = config.execution_observer.begin_isolated_demux_session();
        let mut source = Self {
            child,
            stdin: None,
            messages: None,
            protocol_reader: None,
            stderr_reader: None,
            lifecycle,
            next_command_id: 1,
            poisoned: false,
            stderr_evidence: Vec::new(),
            cleanup_deadline: None,
            cleanup_receipt: None,
        };
        let setup = (|| -> Result<(), IsolatedDemuxOpenError> {
            let mut stdin = source.child.stdin.take().ok_or_else(|| {
                IsolatedDemuxOpenError::Failed("Preview demux stdin was not piped".to_owned())
            })?;
            write_worker_request(&mut stdin, nonce, path, source_revision, video_stream_index)
                .and_then(|()| stdin.flush())
                .map_err(|error| {
                    IsolatedDemuxOpenError::Failed(format!(
                        "send Preview demux worker request: {error}"
                    ))
                })?;
            source.stdin = Some(stdin);
            let stdout = source.child.stdout.take().ok_or_else(|| {
                IsolatedDemuxOpenError::Failed("Preview demux stdout was not piped".to_owned())
            })?;
            let stderr = source.child.stderr.take().ok_or_else(|| {
                IsolatedDemuxOpenError::Failed("Preview demux stderr was not piped".to_owned())
            })?;
            let (message_tx, message_rx) = mpsc::sync_channel(IPC_QUEUE_CAPACITY);
            source.messages = Some(message_rx);
            source.protocol_reader = Some(
                thread::Builder::new()
                    .name("mondrian-preview-demux-ipc".to_owned())
                    .spawn(move || read_protocol_stream(stdout, nonce, message_tx))
                    .map_err(|error| {
                        isolated_demux_spawn_error(
                            "start Preview demux protocol reader",
                            "start Preview demux protocol reader".to_owned(),
                            error,
                        )
                    })?,
            );
            source.stderr_reader = Some(
                thread::Builder::new()
                    .name("mondrian-preview-demux-stderr".to_owned())
                    .spawn(move || drain_bounded_stderr(stderr))
                    .map_err(|error| {
                        isolated_demux_spawn_error(
                            "start Preview demux stderr reader",
                            "start Preview demux stderr reader".to_owned(),
                            error,
                        )
                    })?,
            );
            Ok(())
        })();
        if let Err(error) = setup {
            let cleanup = source.terminate(PreviewIsolatedDemuxTermination::Failed);
            return Err(match error {
                IsolatedDemuxOpenError::ExecutionResourceUnavailable {
                    operation, source, ..
                } => IsolatedDemuxOpenError::ExecutionResourceUnavailable {
                    operation,
                    source,
                    cleanup: Some(format!("{cleanup:?}")),
                },
                error => IsolatedDemuxOpenError::Failed(format!("{error}; cleanup: {cleanup:?}")),
            });
        }
        let open = source.receive_stream(video_stream_index, should_cancel, on_open_phase)?;
        open.source.lifecycle.record_ready();
        Ok(open)
    }

    /// Only the matching release acknowledgement proves that the file
    /// is replaceable. Any failure consumes the process under the original
    /// close deadline instead of publishing an ambiguous idle owner.
    pub(super) fn release_input(mut self: Box<Self>) -> Option<Box<Self>> {
        let deadline = self.closure_deadline();
        let command_id = self.next_command_id;
        let ack_deadline = deadline - CLEAN_CLOSE_GRACE / 2;
        self.send_command(DemuxWorkerCommand::ReleaseInput { command_id }).ok()?;
        match self.wait_for_message(&|| Instant::now() >= ack_deadline) {
            Ok(DemuxProtocolMessage::InputReleased { command_id: observed })
                if observed == command_id =>
            {
                self.cleanup_deadline = None;
                Some(self)
            }
            _ => {
                self.terminate(PreviewIsolatedDemuxTermination::Failed);
                None
            }
        }
    }

    pub(super) fn reopen(
        mut self,
        video_stream_index: Option<u32>,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
        on_open_phase: &mut dyn FnMut(DemuxOpenPhase),
    ) -> Result<IsolatedDemuxOpen, IsolatedDemuxOpenError> {
        if should_cancel() {
            return Err(IsolatedDemuxOpenError::Canceled);
        }
        self.send_command(DemuxWorkerCommand::Reopen { command_id: self.next_command_id })
            .map_err(IsolatedDemuxOpenError::Failed)?;
        self.receive_stream(video_stream_index, should_cancel, on_open_phase)
    }

    fn receive_stream(
        mut self,
        video_stream_index: Option<u32>,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
        on_open_phase: &mut dyn FnMut(DemuxOpenPhase),
    ) -> Result<IsolatedDemuxOpen, IsolatedDemuxOpenError> {
        let mut open_phases_seen = 0_u8;
        let stream = loop {
            match self.wait_for_message(should_cancel) {
                Ok(DemuxProtocolMessage::OpenPhase(DemuxOpenPhase::InputOpen))
                    if open_phases_seen == 0 =>
                {
                    on_open_phase(DemuxOpenPhase::InputOpen);
                    open_phases_seen = 1;
                }
                Ok(DemuxProtocolMessage::OpenPhase(DemuxOpenPhase::StreamInfo))
                    if open_phases_seen == 1 =>
                {
                    on_open_phase(DemuxOpenPhase::StreamInfo);
                    open_phases_seen = 2;
                }
                Ok(DemuxProtocolMessage::Stream(stream)) if open_phases_seen == 2 => break stream,
                Ok(DemuxProtocolMessage::Error { command_id: 0, message }) => {
                    let message = self.failure_with_stderr(message);
                    return Err(IsolatedDemuxOpenError::Failed(message));
                }
                Ok(_) => {
                    self.terminate(PreviewIsolatedDemuxTermination::Failed);
                    return Err(IsolatedDemuxOpenError::Failed(
                        "Preview demux worker violated open-phase ordering".to_owned(),
                    ));
                }
                Err(IsolatedDemuxOpenError::Canceled) => {
                    self.terminate(PreviewIsolatedDemuxTermination::Canceled);
                    return Err(IsolatedDemuxOpenError::Canceled);
                }
                Err(error) => {
                    self.terminate(PreviewIsolatedDemuxTermination::Failed);
                    return Err(error);
                }
            }
        };
        if let Some(requested) = video_stream_index
            && stream.stream_index != requested as usize
        {
            let observed = stream.stream_index;
            self.terminate(PreviewIsolatedDemuxTermination::Failed);
            return Err(IsolatedDemuxOpenError::Failed(format!(
                    "Preview demux worker returned physical stream {observed} for requested stream {requested}"
                )));
        }
        Ok(IsolatedDemuxOpen { source: self, stream })
    }

    pub(super) fn is_healthy(&self) -> bool {
        !self.poisoned
    }

    pub(super) fn seek(
        &mut self,
        min_ts: i64,
        target_ts: i64,
        max_ts: i64,
        flags: i32,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<IsolatedDemuxSeek, String> {
        let command_id = self.send_command(DemuxWorkerCommand::Seek {
            command_id: self.next_command_id,
            min_ts,
            target_ts,
            max_ts,
            flags,
        })?;
        match self.wait_for_message(should_cancel) {
            Ok(DemuxProtocolMessage::SeekComplete { command_id: observed, error_code })
                if observed == command_id =>
            {
                if error_code < 0 {
                    Ok(IsolatedDemuxSeek::Unavailable(error_code))
                } else {
                    self.lifecycle.record_seek_complete();
                    Ok(IsolatedDemuxSeek::Complete)
                }
            }
            Ok(DemuxProtocolMessage::Error { command_id: observed, message })
                if observed == command_id =>
            {
                Err(self.poison_with_stderr(message))
            }
            Ok(message) => Err(self.poison_protocol_mismatch(command_id, &message)),
            Err(IsolatedDemuxOpenError::Canceled) => {
                self.terminate(PreviewIsolatedDemuxTermination::Canceled);
                Ok(IsolatedDemuxSeek::Canceled)
            }
            Err(IsolatedDemuxOpenError::Failed(message)) => {
                self.terminate(PreviewIsolatedDemuxTermination::Failed);
                Err(message)
            }
            Err(error @ IsolatedDemuxOpenError::ExecutionResourceUnavailable { .. }) => {
                self.terminate(PreviewIsolatedDemuxTermination::Failed);
                Err(error.to_string())
            }
        }
    }

    pub(super) fn read_next(
        &mut self,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<IsolatedDemuxRead, String> {
        let command_id =
            self.send_command(DemuxWorkerCommand::Read { command_id: self.next_command_id })?;
        match self.wait_for_message(should_cancel) {
            Ok(DemuxProtocolMessage::Packet(packet)) if packet.command_id == command_id => {
                self.lifecycle.record_packet();
                Ok(IsolatedDemuxRead::Packet(packet.packet))
            }
            Ok(DemuxProtocolMessage::End { command_id: observed }) if observed == command_id => {
                self.lifecycle.record_end();
                Ok(IsolatedDemuxRead::End)
            }
            Ok(DemuxProtocolMessage::Error { command_id: observed, message })
                if observed == command_id =>
            {
                Err(self.poison_with_stderr(message))
            }
            Ok(message) => Err(self.poison_protocol_mismatch(command_id, &message)),
            Err(IsolatedDemuxOpenError::Canceled) => {
                self.terminate(PreviewIsolatedDemuxTermination::Canceled);
                Ok(IsolatedDemuxRead::Canceled)
            }
            Err(IsolatedDemuxOpenError::Failed(message)) => {
                self.terminate(PreviewIsolatedDemuxTermination::Failed);
                Err(message)
            }
            Err(error @ IsolatedDemuxOpenError::ExecutionResourceUnavailable { .. }) => {
                self.terminate(PreviewIsolatedDemuxTermination::Failed);
                Err(error.to_string())
            }
        }
    }

    fn send_command(&mut self, command: DemuxWorkerCommand) -> Result<u64, String> {
        if self.poisoned {
            return Err("Preview demux session is no longer reusable".to_owned());
        }
        let command_id = command.command_id();
        if command_id != self.next_command_id {
            return Err(format!(
                "Preview demux command id {command_id} did not match expected {}",
                self.next_command_id
            ));
        }
        let result = self
            .stdin
            .as_mut()
            .ok_or_else(|| "Preview demux worker command pipe is closed".to_owned())
            .and_then(|stdin| {
                write_worker_command(stdin, command)
                    .and_then(|()| stdin.flush())
                    .map_err(|error| format!("send Preview demux command {command_id}: {error}"))
            });
        if let Err(message) = result {
            self.terminate(PreviewIsolatedDemuxTermination::Failed);
            return Err(message);
        }
        let Some(next_command_id) = self.next_command_id.checked_add(1) else {
            self.terminate(PreviewIsolatedDemuxTermination::Failed);
            return Err("Preview demux command identifier overflow".to_owned());
        };
        self.next_command_id = next_command_id;
        Ok(command_id)
    }

    fn wait_for_message(
        &mut self,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<DemuxProtocolMessage, IsolatedDemuxOpenError> {
        loop {
            if should_cancel() {
                return Err(IsolatedDemuxOpenError::Canceled);
            }
            let Some(messages) = self.messages.as_ref() else {
                return Err(IsolatedDemuxOpenError::Failed(
                    "Preview demux worker response channel is closed".to_owned(),
                ));
            };
            match messages.recv_timeout(IPC_POLL_INTERVAL) {
                Ok(Ok(message)) => return Ok(message),
                Ok(Err(error)) => {
                    return Err(IsolatedDemuxOpenError::Failed(format!(
                        "Preview demux protocol failed: {error}"
                    )))
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let status = self.child.try_wait().ok().flatten();
                    return Err(IsolatedDemuxOpenError::Failed(format!(
                        "Preview demux worker exited before a response{}",
                        status.map_or_else(String::new, |status| format!(" ({status})"))
                    )));
                }
            }
        }
    }

    fn poison_protocol_mismatch(
        &mut self,
        command_id: u64,
        message: &DemuxProtocolMessage,
    ) -> String {
        let observed = message_command_id(message)
            .map_or_else(|| "non-command response".to_owned(), |id| id.to_string());
        self.terminate(PreviewIsolatedDemuxTermination::Failed);
        format!("Preview demux response {observed} did not match command {command_id}")
    }

    fn poison_with_stderr(&mut self, message: String) -> String {
        self.poisoned = true;
        self.failure_with_stderr(message)
    }

    fn failure_with_stderr(&mut self, message: String) -> String {
        let cleanup = self.terminate(PreviewIsolatedDemuxTermination::Failed);
        format!(
            "{message}; stderr: {}; native/pipe cleanup: {cleanup:?}",
            String::from_utf8_lossy(&self.stderr_evidence)
        )
    }

    fn closure_deadline(&mut self) -> Instant {
        *self.cleanup_deadline.get_or_insert_with(|| Instant::now() + CLEAN_CLOSE_GRACE)
    }

    pub(super) fn close_for_origin_restart(&mut self) -> Result<(), String> {
        self.close();
        match self.cleanup_receipt.as_ref() {
            Some(receipt) if receipt.all_resources_released() => Ok(()),
            receipt => Err(format!(
                "demux origin restart lacks consuming closure: {receipt:?}"
            )),
        }
    }

    fn close(&mut self) {
        if self.cleanup_receipt.is_some() {
            return;
        }
        let deadline = self.closure_deadline();
        if !self.poisoned {
            let command_id = self.next_command_id;
            if self.send_command(DemuxWorkerCommand::Close { command_id }).is_ok() {
                // Reserve part of this one deadline for native reap and both readers.
                let acknowledgment_deadline =
                    Instant::now() + deadline.saturating_duration_since(Instant::now()) / 2;
                while Instant::now() < acknowledgment_deadline {
                    let Some(messages) = self.messages.as_ref() else {
                        break;
                    };
                    match messages.recv_timeout(
                        IPC_POLL_INTERVAL
                            .min(acknowledgment_deadline.saturating_duration_since(Instant::now())),
                    ) {
                        Ok(Ok(DemuxProtocolMessage::Closed { command_id: observed }))
                            if observed == command_id =>
                        {
                            self.terminate(PreviewIsolatedDemuxTermination::CleanClose);
                            return;
                        }
                        Ok(_) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
            }
        }
        self.terminate(if self.poisoned {
            PreviewIsolatedDemuxTermination::Failed
        } else {
            PreviewIsolatedDemuxTermination::ForcedClose
        });
    }

    fn terminate(
        &mut self,
        mut termination: PreviewIsolatedDemuxTermination,
    ) -> crate::SupervisedProcessCleanupReceipt {
        if let Some(receipt) = &self.cleanup_receipt {
            return receipt.clone();
        }
        self.poisoned = true;
        let deadline = self.closure_deadline();
        self.stdin.take();
        self.messages.take();
        self.child.stdin.take();
        self.child.stdout.take();
        self.child.stderr.take();
        let mut passive_wait_error = None;
        if termination == PreviewIsolatedDemuxTermination::CleanClose {
            let passive_deadline =
                Instant::now() + deadline.saturating_duration_since(Instant::now()) / 2;
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => break,
                    Err(error) => {
                        passive_wait_error = Some(error.to_string());
                        termination = PreviewIsolatedDemuxTermination::ForcedClose;
                        break;
                    }
                    Ok(None) if Instant::now() < passive_deadline => {
                        thread::sleep(IPC_POLL_INTERVAL)
                    }
                    Ok(None) => {
                        termination = PreviewIsolatedDemuxTermination::ForcedClose;
                        break;
                    }
                }
            }
        }
        let mut receipt = crate::process_supervisor::terminate_and_reap(&mut self.child, deadline);
        if let Some(passive) = passive_wait_error {
            receipt.wait_error = Some(match receipt.wait_error.take() {
                Some(forced) => format!(
                    "clean-close observation: {passive}; forced cleanup observation: {forced}"
                ),
                None => passive,
            });
        }
        if let Some(reader) = self.protocol_reader.take() {
            receipt.stdout_error =
                crate::process_supervisor::join_worker_until(reader, deadline).err();
        }
        if let Some(reader) = self.stderr_reader.take() {
            match crate::process_supervisor::join_worker_until(reader, deadline) {
                Ok(bytes) => self.stderr_evidence = bytes,
                Err(error) => receipt.stderr_error = Some(error),
            }
        }
        receipt.deadline_exceeded |=
            !receipt.all_resources_released() && Instant::now() >= deadline;
        // Process counters describe observed native exit, never a kill request.
        if receipt.native_exit_observed {
            self.lifecycle.settle(termination);
        }
        crate::ffmpeg_command::record_native_cleanup(self.child.id(), &receipt);
        self.cleanup_receipt = Some(receipt.clone());
        receipt
    }
}

impl Drop for IsolatedDemuxSession {
    fn drop(&mut self) {
        self.close();
    }
}

fn message_command_id(message: &DemuxProtocolMessage) -> Option<u64> {
    match message {
        DemuxProtocolMessage::OpenPhase(_) | DemuxProtocolMessage::Stream(_) => None,
        DemuxProtocolMessage::SeekComplete { command_id, .. }
        | DemuxProtocolMessage::End { command_id }
        | DemuxProtocolMessage::InputReleased { command_id }
        | DemuxProtocolMessage::Closed { command_id }
        | DemuxProtocolMessage::Error { command_id, .. } => Some(*command_id),
        DemuxProtocolMessage::Packet(packet) => Some(packet.command_id),
    }
}

fn read_protocol_stream(
    stdout: impl Read,
    nonce: [u8; 16],
    messages: SyncSender<io::Result<DemuxProtocolMessage>>,
) {
    // Bound read-ahead to one small transport buffer. The command/reply owner
    // still admits exactly one packet; scalar fields do not each cause a syscall.
    let mut stdout = io::BufReader::with_capacity(64 * 1024, stdout);
    if let Err(error) = read_protocol_preamble(&mut stdout, nonce) {
        let _ = messages.send(Err(error));
        return;
    }
    #[derive(Clone, Copy)]
    enum InputState {
        Opening,
        Active,
        Released,
    }
    use DemuxProtocolMessage as Reply;
    use InputState::*;
    let mut input = Opening;
    loop {
        let message = read_message(&mut stdout);
        match (input, &message) {
            (Opening, Ok(Reply::OpenPhase(_))) => {}
            (Opening, Ok(Reply::Stream(_))) => input = Active,
            (Active, Ok(Reply::Packet(_) | Reply::SeekComplete { .. } | Reply::End { .. })) => {}
            (Active, Ok(Reply::InputReleased { .. })) => input = Released,
            (Released, Ok(Reply::OpenPhase(DemuxOpenPhase::InputOpen))) => input = Opening,
            (Active | Released, Ok(Reply::Closed { .. } | Reply::Error { .. }))
            | (Opening, Ok(Reply::Error { command_id: 0, .. }))
            | (_, Err(_)) => {
                let _ = messages.send(message);
                return;
            }
            _ => {
                let _ = messages.send(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Preview demux reply does not match input ownership",
                )));
                return;
            }
        }
        if messages.send(message).is_err() {
            return;
        }
    }
}

fn drain_bounded_stderr(mut stderr: impl Read) -> Vec<u8> {
    let mut evidence = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => return evidence,
            Ok(read) => {
                let remaining = MAX_STDERR_EVIDENCE_BYTES.saturating_sub(evidence.len());
                evidence.extend_from_slice(&chunk[..read.min(remaining)]);
            }
        }
    }
}

fn launch_nonce() -> [u8; 16] {
    let sequence = NEXT_LAUNCH_NONCE.fetch_add(1, Ordering::Relaxed);
    let clock = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let mut nonce = [0_u8; 16];
    nonce[..8].copy_from_slice(&sequence.to_le_bytes());
    nonce[8..].copy_from_slice(&(clock ^ u64::from(std::process::id())).to_le_bytes());
    nonce
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn demux_spawn_resource_exhaustion_remains_structured() {
        let failure = isolated_demux_spawn_error(
            "start Preview demux protocol reader",
            "start Preview demux protocol reader".to_owned(),
            io::Error::from(io::ErrorKind::WouldBlock),
        );

        assert!(matches!(
            failure,
            IsolatedDemuxOpenError::ExecutionResourceUnavailable {
                operation: "start Preview demux protocol reader",
                source,
                cleanup: None,
            } if source.kind() == io::ErrorKind::WouldBlock
        ));
    }

    #[test]
    fn demux_spawn_configuration_failure_is_not_resource_exhaustion() {
        let failure = isolated_demux_spawn_error(
            "start Preview demux worker",
            "start Preview demux worker /restricted/helper".to_owned(),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );

        assert!(matches!(failure, IsolatedDemuxOpenError::Failed(message)
            if message.contains("/restricted/helper")
                && message.to_ascii_lowercase().contains("permission denied")));
    }

    #[test]
    fn protocol_reader_batches_small_fields_without_changing_failure_contract() {
        use super::super::demux_protocol::{write_error_message, write_protocol_preamble};
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;
        struct CountedReader {
            data: io::Cursor<Vec<u8>>,
            calls: Arc<AtomicUsize>,
        }
        impl Read for CountedReader {
            fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                self.data.read(destination)
            }
        }
        let nonce = [7; 16];
        let mut wire = Vec::new();
        write_protocol_preamble(&mut wire, nonce).expect("actual protocol preamble");
        write_error_message(&mut wire, 0, "provider open failed").expect("actual terminal reply");
        let calls = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::sync_channel(IPC_QUEUE_CAPACITY);
        read_protocol_stream(
            CountedReader {
                data: io::Cursor::new(wire),
                calls: Arc::clone(&calls),
            },
            nonce,
            tx,
        );
        assert!(
            matches!(rx.recv().expect("terminal reply").expect("valid protocol"),
            DemuxProtocolMessage::Error { command_id: 0, message } if message == "provider open failed")
        );
        assert!(
            rx.recv().is_err(),
            "terminal failure closes the exact reader"
        );
        assert!(
            calls.load(Ordering::Relaxed) <= 2,
            "one available protocol burst must not issue one OS read per scalar: {} reads",
            calls.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn demux_cleanup_preserves_both_pipe_failures_and_original_deadline() {
        let child = crate::ffmpeg_command::spawn_native_helper(
            std::process::Command::new(std::env::current_exe().expect("test executable"))
                .arg("shutdown_child_fixture")
                .env("MONDRIAN_AUDIO_SHUTDOWN_CHILD_FIXTURE", "1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("disposable native child");
        let observer = PreviewDecodeExecutionObserver::new();
        let lifecycle = observer.begin_isolated_demux_session();
        let (release, blocked) = mpsc::channel();
        let (finished, done) = mpsc::channel();
        let reader = thread::spawn(move || {
            let _ = blocked.recv();
            let _ = finished.send(());
        });
        let stderr = thread::spawn(|| -> Vec<u8> {
            panic!("demux stderr failure");
        });
        while !stderr.is_finished() {
            thread::yield_now();
        }
        let original_deadline = Instant::now() + Duration::from_millis(50);
        let mut session = IsolatedDemuxSession {
            child,
            stdin: None,
            messages: None,
            protocol_reader: Some(reader),
            stderr_reader: Some(stderr),
            lifecycle,
            next_command_id: 1,
            poisoned: false,
            stderr_evidence: Vec::new(),
            cleanup_deadline: Some(original_deadline),
            cleanup_receipt: None,
        };
        let started = Instant::now();
        let receipt = session.terminate(PreviewIsolatedDemuxTermination::Canceled);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(receipt.native_exit_observed);
        assert!(receipt.stdout_error.as_deref().is_some_and(|error| error.contains("deadline")));
        assert!(receipt.stderr_error.as_deref().is_some_and(|error| error.contains("panicked")));
        assert!(receipt.deadline_exceeded);
        assert_eq!(session.cleanup_deadline, Some(original_deadline));
        assert_eq!(
            session.terminate(PreviewIsolatedDemuxTermination::Failed),
            receipt
        );
        assert_eq!(observer.snapshot().isolated_demux.active_sessions, 0);
        release.send(()).expect("release deliberately blocked fixture reader");
        done.recv_timeout(Duration::from_secs(1))
            .expect("fixture reader actually returned");
    }
}
