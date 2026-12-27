//! One decoded command slot for the existing authenticated child connection.
//!
//! The reader never touches native objects, author state, or PCM storage. Only
//! one command may be decoded until the main owner acknowledges its response.

use super::control_stream::ControlStream;
use super::native_worker_command::{decode, NativeCommand};
use crate::AudioProcessorHostError;
use std::io::{self, Read};
#[cfg(test)]
use std::net::{Shutdown, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

pub(super) const NATIVE_MAIN_SERVICE_INTERVAL: Duration = Duration::from_millis(8);
const NATIVE_READER_CANCEL_INTERVAL: Duration = Duration::from_millis(100);

struct SlotState<T> {
    value: Option<T>,
    closed: bool,
}

/// One inline payload borrowed by scoped workers. The owner initializes the
/// platform synchronization storage before handing the slot to another thread.
/// Poison or closure is explicit and cannot publish a phantom completion.
pub(super) struct FixedSlot<T> {
    state: Mutex<SlotState<T>>,
    ready: Condvar,
}

pub(super) enum NativeSlotReceive<T> {
    Value(T),
    TimedOut,
    Closed,
}

impl<T> FixedSlot<T> {
    pub(super) fn new() -> Self {
        let slot = Self {
            state: Mutex::new(SlotState { value: None, closed: false }),
            ready: Condvar::new(),
        };
        // On macOS both primitives allocate their backing on first use. Do
        // this on the creating thread, including for the DSP readiness slot.
        // No waiter exists yet and Condvar notifications are not buffered.
        drop(slot.state.lock().expect("a fresh slot cannot be poisoned"));
        slot.ready.notify_all();
        slot
    }

    pub(super) fn publish(&self, value: T) -> Result<(), AudioProcessorHostError> {
        let mut state = self.state.lock().map_err(|_| failed("native slot", "poisoned state"))?;
        while state.value.is_some() && !state.closed {
            state = self.ready.wait(state).map_err(|_| failed("native slot", "poisoned wait"))?;
        }
        if state.closed {
            return Err(failed("native slot", "owner closed"));
        }
        state.value = Some(value);
        self.ready.notify_all();
        Ok(())
    }

    pub(super) fn take(&self) -> Result<T, AudioProcessorHostError> {
        self.receive_until_closed()?
            .ok_or_else(|| failed("native slot", "owner closed"))
    }

    /// Receive one value, or a deliberate owner closure. Poison remains an error.
    /// Closed state refuses even a queued value from this retired lifetime.
    pub(super) fn receive_until_closed(&self) -> Result<Option<T>, AudioProcessorHostError> {
        let mut state = self.state.lock().map_err(|_| failed("native slot", "poisoned state"))?;
        loop {
            if state.closed {
                return Ok(None);
            }
            if let Some(value) = state.value.take() {
                self.ready.notify_all();
                return Ok(Some(value));
            }
            state = self.ready.wait(state).map_err(|_| failed("native slot", "poisoned wait"))?;
        }
    }

    pub(super) fn take_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<T>, AudioProcessorHostError> {
        self.take_timeout_if(timeout, |_| true)
    }

    fn take_timeout_if(
        &self,
        timeout: Duration,
        accept: impl Fn(&T) -> bool,
    ) -> Result<Option<T>, AudioProcessorHostError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| failed("native slot", "wait deadline overflowed"))?;
        self.take_until_if(deadline, accept)
    }

    pub(super) fn take_until_if(
        &self,
        deadline: Instant,
        accept: impl Fn(&T) -> bool,
    ) -> Result<Option<T>, AudioProcessorHostError> {
        let mut state = self.state.lock().map_err(|_| failed("native slot", "poisoned state"))?;
        loop {
            if state.closed {
                return Err(failed("native slot", "owner closed"));
            }
            if state.value.as_ref().is_some_and(&accept) {
                let value = state.value.take();
                self.ready.notify_all();
                return Ok(value);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            state = self
                .ready
                .wait_timeout(state, deadline.duration_since(now))
                .map_err(|_| failed("native slot", "poisoned timed wait"))?
                .0;
        }
    }

    /// One monotonic wait. Closure is not an idle timeout and cannot invoke a
    /// native callback after the scoped owner has requested teardown.
    pub(super) fn receive_timeout(
        &self,
        timeout: Duration,
    ) -> Result<NativeSlotReceive<T>, AudioProcessorHostError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| failed("native slot", "wait deadline overflowed"))?;
        let mut state = self.state.lock().map_err(|_| failed("native slot", "poisoned state"))?;
        loop {
            if state.closed {
                return Ok(NativeSlotReceive::Closed);
            }
            if let Some(value) = state.value.take() {
                self.ready.notify_all();
                return Ok(NativeSlotReceive::Value(value));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(NativeSlotReceive::TimedOut);
            }
            state = self
                .ready
                .wait_timeout(state, deadline.duration_since(now))
                .map_err(|_| failed("native slot", "poisoned timed wait"))?
                .0;
        }
    }

    pub(super) fn close(&self) {
        // Teardown must wake a borrowed worker even if a callback poisoned the
        // state. Further receives refuse; a queued payload is dropped after join.
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        state.closed = true;
        self.ready.notify_all();
    }
}

pub(super) struct NativeReaderSlots {
    commands: FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
    completed: FixedSlot<()>,
}

/// Poll the existing owner closure without interrupting a partially decoded
/// frame. Socket timeouts stay inside each read, so read_exact retains its
/// progress through both command headers and bounded payloads.
struct NativeCommandReader<'a, R> {
    stream: &'a mut R,
    owner: &'a FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
    // Only this lane owns the read cursor after handoff. One transport read
    // can supply both the header and a short suffix. Any trailing bytes stay
    // here until the owner acknowledges the current command.
    bytes: [u8; super::protocol::WorkerCommand::MAX_HEADER_BYTES],
    unread: std::ops::Range<usize>,
}

impl<'a, R> NativeCommandReader<'a, R> {
    fn new(
        stream: &'a mut R,
        owner: &'a FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
    ) -> Self {
        Self {
            stream,
            owner,
            bytes: [0; super::protocol::WorkerCommand::MAX_HEADER_BYTES],
            unread: 0..0,
        }
    }
}

impl<R: Read> Read for NativeCommandReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let closed = {
                let state = self
                    .owner
                    .state
                    .lock()
                    .map_err(|_| io::Error::other("native reader slot poisoned"))?;
                state.closed
            };
            if closed {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "native reader owner closed",
                ));
            }
            if self.unread.is_empty() {
                let direct = buffer.len() >= self.bytes.len();
                let result = if direct {
                    self.stream.read(buffer)
                } else {
                    self.stream.read(&mut self.bytes)
                };
                match result {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue
                    }
                    Ok(n) if !direct => self.unread = 0..n,
                    result => return result,
                }
            }
            let n = self.unread.len().min(buffer.len());
            let end = self.unread.start + n;
            buffer[..n].copy_from_slice(&self.bytes[self.unread.start..end]);
            self.unread.start = end;
            return Ok(n);
        }
    }
}

pub(super) struct NativeCommandIngress<'a> {
    commands: &'a FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
    completed: &'a FixedSlot<()>,
}

fn run_native_reader(
    stream: &mut impl Read,
    commands: &FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
    completed: &FixedSlot<()>,
    parameter_lanes: usize,
    profile: Option<crate::NativeWorkerLaneResourceProfile>,
) {
    let mut reader = NativeCommandReader::new(stream, commands);
    let result = catch_unwind(AssertUnwindSafe(|| loop {
        let command = decode(&mut reader, parameter_lanes).and_then(|command| {
            if let Some(profile) = profile {
                let empty = crate::NativeHostBufferLayout { bytes: 0, alignment: 1 };
                profile
                    .admit_control_overlap(crate::NativeWorkerControlOverlapLayout {
                        decoded_input: command.owned_input_layout()?,
                        reply_storage: empty,
                        staged_seed: empty,
                    })
                    .map_err(AudioProcessorHostError::from)?;
            }
            Ok(command)
        });
        let terminal_shutdown = matches!(
            &command,
            Ok(NativeCommand::Plain(command)) if command.kind == super::protocol::CommandKind::Shutdown
        );
        let stop = command.is_err();
        if commands.publish(command).is_err() || stop || completed.take().is_err() {
            return;
        }
        // Shutdown retires this connection. After the sole main owner has
        // acknowledged its response, no further decode may delay reader join.
        if terminal_shutdown {
            return;
        }
    }));
    if result.is_err() {
        let _ = commands.publish(Err(failed("native reader", "decoder panicked")));
    }
}

fn editor_relay_accepts(
    entry: &Result<NativeCommand, AudioProcessorHostError>,
    opening: bool,
) -> bool {
    use super::protocol::{CommandKind, WorkerCommand};
    match entry {
        Ok(NativeCommand::PollEditorOpen(_)) => opening,
        Err(_)
        | Ok(NativeCommand::PollObservations(crate::NativeAudioObservationConsumption::Preserve))
        | Ok(NativeCommand::Plain(WorkerCommand {
            kind:
                CommandKind::PollPending
                | CommandKind::Process
                | CommandKind::ProcessAt { .. }
                | CommandKind::ProcessLoop { .. },
            ..
        })) => true,
        _ => false,
    }
}

impl NativeCommandIngress<'_> {
    pub(super) fn receive(&self) -> Result<Option<NativeCommand>, AudioProcessorHostError> {
        self.commands.take_timeout(NATIVE_MAIN_SERVICE_INTERVAL)?.transpose()
    }

    pub(super) fn receive_until(
        &self,
        deadline: Instant,
    ) -> Result<Option<NativeCommand>, AudioProcessorHostError> {
        self.commands.take_until_if(deadline, |_| true)?.transpose()
    }

    /// The reader waits for one acknowledgement, including across a change
    /// of reply writer. Both owners classify the same slot head.
    pub(super) fn receive_editor_relay(
        &self,
        opening: bool,
        accepting: impl Fn() -> bool,
    ) -> Result<Option<NativeCommand>, AudioProcessorHostError> {
        self.commands
            .take_timeout_if(NATIVE_MAIN_SERVICE_INTERVAL, |entry| {
                accepting() && editor_relay_accepts(entry, opening)
            })?
            .transpose()
    }

    pub(super) fn receive_attached_editor_owner_command(
        &self,
    ) -> Result<Option<NativeCommand>, AudioProcessorHostError> {
        self.commands
            .take_timeout_if(NATIVE_MAIN_SERVICE_INTERVAL, |entry| {
                !editor_relay_accepts(entry, false)
            })?
            .transpose()
    }

    pub(super) fn abort_editor_relay(&self) {
        self.commands.close();
    }

    /// Acknowledge only after the current sole writer completed the correlated reply.
    /// The reader decodes the next command on that connection unless Shutdown
    /// completed; its acknowledgement ends the terminal reader loop.
    pub(super) fn acknowledge(&self) -> Result<(), AudioProcessorHostError> {
        self.completed.publish(())
    }
}

pub(super) fn with_native_ingress<T>(
    control: &mut ControlStream,
    parameter_lanes: usize,
    profile: Option<crate::NativeWorkerLaneResourceProfile>,
    main: impl FnOnce(
        &mut ControlStream,
        &NativeCommandIngress<'_>,
    ) -> Result<T, AudioProcessorHostError>,
) -> Result<T, AudioProcessorHostError> {
    // This is a cancellation polling interval, not an idle command deadline.
    // The reader retains partial frames across polls.
    let (mut reader, stop) = control
        .ingress_reader(NATIVE_READER_CANCEL_INTERVAL)
        .map_err(|error| failed("native reader", error))?;
    let slots = NativeReaderSlots {
        commands: FixedSlot::new(),
        completed: FixedSlot::new(),
    };
    if let Some(profile) = profile {
        let mut actual = profile.owning_layouts();
        let layout = std::alloc::Layout::for_value(&slots);
        actual.reader_slots =
            crate::NativeHostBufferLayout { bytes: layout.size(), alignment: layout.align() };
        let empty = crate::NativeHostBufferLayout { bytes: 0, alignment: 1 };
        profile
            .admit_observed_lane_owners(
                actual,
                crate::NativeWorkerControlOverlapLayout {
                    decoded_input: empty,
                    reply_storage: empty,
                    staged_seed: empty,
                },
            )
            .map_err(AudioProcessorHostError::from)?;
    }
    let commands = &slots.commands;
    let completed = &slots.completed;
    std::thread::scope(|scope| {
        let task = std::thread::Builder::new()
            .name("native-audio-control-reader".to_owned())
            .stack_size(crate::SCOPED_NATIVE_READER_STACK_BYTES)
            .spawn_scoped(scope, || {
                run_native_reader(&mut reader, commands, completed, parameter_lanes, profile);
            })
            .map_err(|error| failed("native reader spawn", error))?;
        let result = catch_unwind(AssertUnwindSafe(|| {
            main(control, &NativeCommandIngress { commands, completed })
        }))
        .unwrap_or(Err(AudioProcessorHostError::AdapterPanicked(
            "native main command service",
        )));
        // Release blocked slot users and stop only the read half. The parent
        // can still observe an already-written shutdown or error response.
        commands.close();
        completed.close();
        let shutdown = stop.stop(control);
        let joined = task.join();
        let shutdown = match shutdown {
            Err(error) if error.kind() != std::io::ErrorKind::NotConnected => {
                Err(failed("native reader shutdown", error))
            }
            _ => Ok(()),
        };
        let joined = joined.map_err(|_| failed("native reader join", "reader panicked"));
        settle_ingress(result, shutdown, joined)
    })
}

/// No primary error can skip join or hide a separate cancellation failure.
fn settle_ingress<T>(
    result: Result<T, AudioProcessorHostError>,
    shutdown: Result<(), AudioProcessorHostError>,
    joined: Result<(), AudioProcessorHostError>,
) -> Result<T, AudioProcessorHostError> {
    match (result, shutdown, joined) {
        (result, Ok(()), Ok(())) => result,
        (result, shutdown, joined) => {
            let mut detail = String::new();
            if let Err(error) = result {
                detail.push_str(&format!("operation: {error}; "));
            }
            if let Err(error) = shutdown {
                detail.push_str(&format!("reader cancellation: {error}; "));
            }
            if let Err(error) = joined {
                detail.push_str(&format!("reader join: {error}; "));
            }
            Err(failed("native reader lifetime", detail))
        }
    }
}

fn failed(operation: &'static str, detail: impl std::fmt::Display) -> AudioProcessorHostError {
    AudioProcessorHostError::WorkerFailed { operation, detail: detail.to_string() }
}

#[cfg(test)]
mod tests {
    use super::super::protocol::{CommandKind, WorkerCommand};
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn native_reader_coalesces_fixed_requests_and_keeps_fragmented_bytes_in_order() {
        use crate::NativeAudioObservationConsumption::Preserve;

        struct Transport<'a> {
            data: &'a [u8],
            chunk: usize,
            reads: usize,
        }
        impl Read for Transport<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                let limit = self.chunk.min(bytes.len());
                self.data.read(&mut bytes[..limit])
            }
        }

        let command = WorkerCommand {
            kind: CommandKind::ProcessLoop { execution_start_sample: 97, loop_samples: [7, 37] },
            transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
            start_sample: 7,
            frames: 6,
            event_count: 0,
            note_count: 0,
        };
        let mut wire = Vec::new();
        super::super::native_audio_object_wire::write_observation_poll(&mut wire, Preserve)
            .unwrap();
        command.write_to(&mut wire).unwrap();
        let owner = FixedSlot::new();
        for chunk in 1..=wire.len() {
            let mut stream = Transport { data: &wire, chunk, reads: 0 };
            let mut reader = NativeCommandReader::new(&mut stream, &owner);
            assert!(matches!(
                decode(&mut reader, 0).unwrap(),
                NativeCommand::PollObservations(Preserve)
            ));
            assert!(
                matches!(decode(&mut reader, 0).unwrap(), NativeCommand::Plain(c) if c == command)
            );
            assert!(stream.data.is_empty());
            if chunk == wire.len() {
                assert_eq!(stream.reads, 2);
            }
        }
    }

    #[test]
    fn native_reader_closure_revokes_buffered_input() {
        let owner = FixedSlot::new();
        let mut stream = b"pending".as_slice();
        let mut reader = NativeCommandReader::new(&mut stream, &owner);
        let mut byte = [0];
        reader.read_exact(&mut byte).unwrap();
        assert!(!reader.unread.is_empty());
        owner.close();
        assert_eq!(
            reader.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }

    #[test]
    fn native_fixed_slot_first_exchange_needs_no_worker_allocation() {
        use crate::processor_isolation::measure_host_allocations_for_test;

        let slot = FixedSlot::new();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                measure_host_allocations_for_test(|| {
                    slot.publish(7).unwrap();
                    slot.take().unwrap()
                })
            });
            let (value, allocations) = worker.join().unwrap();
            assert_eq!(value, 7);
            assert_eq!(allocations, [0; 4]);
        });
    }

    #[test]
    fn native_fixed_slot_preserves_backpressure_and_close_wakes_writer() {
        let slot = FixedSlot::new();
        slot.publish(1).expect("first value");
        std::thread::scope(|scope| {
            let (entered, observe) = mpsc::channel();
            let borrowed_slot = &slot;
            let writer = scope.spawn(move || {
                entered.send(()).expect("entered signal");
                borrowed_slot.publish(2)
            });
            observe.recv().expect("writer entered");
            assert_eq!(slot.take().expect("first admitted value"), 1);
            assert_eq!(slot.take().expect("second admitted value"), 2);
            writer.join().expect("writer join").expect("both published");
            slot.publish(3).expect("third value");
            let (entered, observe) = mpsc::channel();
            let borrowed_slot = &slot;
            let writer = scope.spawn(move || {
                entered.send(()).expect("entered signal");
                borrowed_slot.publish(4)
            });
            observe.recv().expect("writer entered");
            slot.close();
            assert!(writer.join().expect("writer join").is_err());
            assert!(
                slot.take().is_err(),
                "closed owners cannot leak a queued result into a fresh lifetime"
            );
        });
    }

    #[test]
    fn native_fixed_slot_timeout_does_not_drop_published_value() {
        let slot = FixedSlot::new();
        assert!(slot.take_timeout(Duration::ZERO).expect("empty timeout").is_none());
        slot.publish(9).expect("published");
        assert_eq!(
            slot.take_timeout(Duration::ZERO).expect("ready timeout"),
            Some(9)
        );
        assert!(slot.take_timeout(Duration::ZERO).expect("drained timeout").is_none());
    }

    #[test]
    fn native_reader_shutdown_ack_exits_without_owner_close_or_another_read() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("test endpoint");
        let mut parent = TcpStream::connect(listener.local_addr().expect("test address"))
            .expect("parent connection");
        let (mut reader, _) = listener.accept().expect("reader connection");
        reader
            .set_read_timeout(Some(NATIVE_READER_CANCEL_INTERVAL))
            .expect("cancellation poll");
        let commands = FixedSlot::new();
        let completed = FixedSlot::new();
        let (exited, observe_exit) = mpsc::channel();
        struct Cleanup<'a> {
            commands: &'a FixedSlot<Result<NativeCommand, AudioProcessorHostError>>,
            completed: &'a FixedSlot<()>,
            socket: TcpStream,
        }
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                self.commands.close();
                self.completed.close();
                let _ = self.socket.shutdown(Shutdown::Both);
            }
        }
        let cleanup_socket = parent.try_clone().expect("unwind cleanup handle");
        std::thread::scope(|scope| {
            // This guard runs before scoped join on every assertion/panic path.
            let cleanup = Cleanup {
                commands: &commands,
                completed: &completed,
                socket: cleanup_socket,
            };
            let task = scope.spawn(|| {
                run_native_reader(&mut reader, &commands, &completed, 0, None);
                exited.send(()).expect("reader exit signal");
            });
            WorkerCommand {
                transport_activity: None,
                kind: CommandKind::Shutdown,
                start_sample: 0,
                frames: 0,
                event_count: 0,
                note_count: 0,
            }
            .write_to(&mut parent)
            .expect("terminal request");
            let terminal = commands
                .take_timeout(Duration::from_secs(2))
                .expect("request slot")
                .expect("decoded request")
                .expect("valid request");
            assert!(
                matches!(terminal, NativeCommand::Plain(command) if command.kind == CommandKind::Shutdown)
            );
            completed.publish(()).expect("owner acknowledges response");
            // Keep the owner and both socket halves open. A terminal reader
            // must exit because of the acknowledged command, not cancellation.
            let exited_before_cancellation =
                observe_exit.recv_timeout(Duration::from_secs(1)).is_ok();
            // Settle the scoped thread even when the original behavior fails.
            drop(cleanup);
            task.join().expect("reader join");
            assert!(
                exited_before_cancellation,
                "acknowledged Shutdown attempted another read"
            );
        });
    }

    #[test]
    fn native_reader_does_not_decode_a_second_request_before_first_response_ack() {
        use super::super::protocol::WorkerResponse;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("test endpoint");
        let endpoint = listener.local_addr().expect("test address");
        std::thread::scope(|scope| {
            let parent = scope.spawn(move || {
                let mut socket = TcpStream::connect(endpoint).expect("parent connection");
                socket.set_read_timeout(Some(Duration::from_secs(2))).expect("parent deadline");
                for start_sample in [17, 31] {
                    WorkerCommand {
                        transport_activity: None,
                        kind: CommandKind::EnterState,
                        start_sample,
                        frames: 0,
                        event_count: 0,
                        note_count: 0,
                    }
                    .write_to(&mut socket)
                    .expect("queued parent request");
                }
                for _ in 0..2 {
                    assert_eq!(
                        WorkerResponse::read_from(&mut socket).expect("correlated response"),
                        WorkerResponse::Completed
                    );
                }
            });
            let (socket, _) = listener.accept().expect("existing child connection");
            let mut socket = ControlStream::worker_tcp(socket);
            with_native_ingress(&mut socket, 0, None, |writer, ingress| {
                let first = loop {
                    if let Some(command) = ingress.receive()? {
                        break command;
                    }
                };
                let NativeCommand::Plain(first) = first else {
                    panic!("exact plain request");
                };
                assert_eq!(first.start_sample, 17);
                assert!(
                    ingress.receive()?.is_none(),
                    "unacknowledged request must own the only decode slot"
                );
                WorkerResponse::Completed.write_to(writer).expect("first completed response");
                ingress.acknowledge()?;
                let second = loop {
                    if let Some(command) = ingress.receive()? {
                        break command;
                    }
                };
                let NativeCommand::Plain(second) = second else {
                    panic!("exact second request");
                };
                assert_eq!(second.start_sample, 31);
                WorkerResponse::Completed.write_to(writer).expect("second completed response");
                // No next decode is admitted. Deliberate owner teardown wakes
                // the reader waiting for this final response acknowledgement.
                Ok(())
            })
            .expect("joined sole-reader lifetime");
            parent.join().expect("parent completed");
        });
    }

    #[test]
    fn native_reader_owner_cancellation_joins_a_partial_header_read() {
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("test endpoint");
        let endpoint = listener.local_addr().expect("test address");
        std::thread::scope(|scope| {
            let (sent, received) = mpsc::channel();
            let (released, release) = mpsc::channel();
            let parent = scope.spawn(move || {
                let mut socket = TcpStream::connect(endpoint).expect("parent connection");
                socket.write_all(&[77, 65, 85, 68]).expect("only partial command header");
                sent.send(()).expect("partial header published");
                release
                    .recv_timeout(Duration::from_secs(2))
                    .expect("child must finish its owned cancellation");
            });
            let (socket, _) = listener.accept().expect("existing child connection");
            let mut socket = ControlStream::worker_tcp(socket);
            received
                .recv_timeout(Duration::from_secs(2))
                .expect("real parent partial header");
            with_native_ingress(&mut socket, 0, None, |_, ingress| {
                assert!(
                    ingress.receive()?.is_none(),
                    "partial bytes cannot produce a phantom command"
                );
                Ok(())
            })
            .expect("cancellation must shut down and join the exact blocked reader");
            released.send(()).expect("native owner joined");
            parent.join().expect("parent completed");
        });
    }

    fn assert_partial_request_survives_cancel_polls(
        wire: Vec<u8>,
        split: usize,
        parameter_lanes: usize,
        check: impl FnOnce(NativeCommand),
    ) {
        use super::super::protocol::WorkerResponse;
        use std::io::Write;
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("test endpoint");
        let endpoint = listener.local_addr().expect("test address");
        std::thread::scope(|scope| {
            let (sent, received) = mpsc::channel();
            let (continue_write, continue_read) = mpsc::channel();
            let parent = scope.spawn(move || {
                let mut socket = TcpStream::connect(endpoint).expect("parent connection");
                socket.set_read_timeout(Some(Duration::from_secs(2))).expect("parent deadline");
                socket.write_all(&wire[..split]).expect("partial request");
                sent.send(()).expect("partial request published");
                continue_read.recv_timeout(Duration::from_secs(2)).expect("child polled");
                socket.write_all(&wire[split..]).expect("remaining request");
                assert_eq!(
                    WorkerResponse::read_from(&mut socket).expect("one correlated response"),
                    WorkerResponse::Completed
                );
            });
            let (socket, _) = listener.accept().expect("existing child connection");
            let mut socket = ControlStream::worker_tcp(socket);
            received.recv_timeout(Duration::from_secs(2)).expect("real partial request");
            with_native_ingress(&mut socket, parameter_lanes, None, |writer, ingress| {
                let pending = Instant::now();
                let poll_span = NATIVE_READER_CANCEL_INTERVAL * 2 + Duration::from_millis(20);
                while pending.elapsed() < poll_span {
                    assert!(
                        ingress.receive()?.is_none(),
                        "idle polls must retain partial bytes without publishing a command/error"
                    );
                }
                continue_write.send(()).expect("allow exact request completion");
                let command = loop {
                    if let Some(command) = ingress.receive()? {
                        break command;
                    }
                };
                check(command);
                WorkerResponse::Completed.write_to(writer).expect("one completed response");
                ingress.acknowledge()?;
                Ok(())
            })
            .expect("partial request retains one decoder and joins its owner");
            parent.join().expect("parent completed");
        });
    }

    #[test]
    fn native_reader_partial_header_survives_multiple_cancel_polls() {
        let mut wire = Vec::new();
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::EnterState,
            start_sample: 17,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut wire)
        .expect("current typed header");
        assert_eq!(wire.len(), 32);
        assert_partial_request_survives_cancel_polls(wire, 4, 0, |command| {
            let NativeCommand::Plain(command) = command else {
                panic!("exact plain request");
            };
            assert_eq!(command.kind, CommandKind::EnterState);
            assert_eq!(command.start_sample, 17);
            assert_eq!(command.frames, 0);
            assert_eq!(command.event_count, 0);
        });
    }

    #[test]
    fn native_reader_partial_control_body_survives_multiple_cancel_polls() {
        use super::super::native_configuration_control::{
            NativeConfigurationControlRequest, NativeRequestCohort,
        };
        use super::super::native_configuration_wire;
        use std::num::NonZeroU64;
        let cohort =
            NativeRequestCohort::new(7, mondrian_core::NativeAudioReprepareRequest::ClapRestart)
                .expect("cohort");
        let token = NonZeroU64::new(31).expect("token");
        let values = [None, Some(0.75)];
        let mut wire = Vec::new();
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::ServiceConfiguration,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut wire)
        .expect("current typed header");
        native_configuration_wire::write_request(
            &mut wire,
            &NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &values,
                configuration_limit_bytes: 32,
                control_buffer_grant_bytes: 64,
            },
        )
        .expect("current bounded control body");
        // Leave only the final half of the second f64 unsent, exercising
        // read_exact progress through a payload as well as the command header.
        let split = wire.len() - 4;
        assert_partial_request_survives_cancel_polls(wire, split, 2, |command| {
            let NativeCommand::Configuration(command) = command else {
                panic!("exact configuration request");
            };
            let owned_value_bytes = command.value_bytes().expect("actual value allocation");
            let request = command.borrow().expect("admitted bounded values");
            assert_eq!(request.expected_cohort, cohort);
            assert_eq!(request.control_token, token);
            assert_eq!(request.canonical_constant_values, &values);
            assert_eq!(request.configuration_limit_bytes, 32);
            assert_eq!(request.control_buffer_grant_bytes, 64 - owned_value_bytes);
        });
    }

    #[test]
    fn native_reader_primary_failure_does_not_hide_independent_cancel_or_join_failure() {
        let original = AudioProcessorHostError::InvalidContract("original admission".into());
        assert_eq!(
            settle_ingress::<()>(Err(original.clone()), Ok(()), Ok(())),
            Err(original)
        );
        let result = settle_ingress::<()>(
            Err(AudioProcessorHostError::InvalidContract(
                "original admission".into(),
            )),
            Err(failed("native reader shutdown", "cancel failure")),
            Err(failed("native reader join", "join failure")),
        )
        .expect_err("all actual lifetime failures remain visible");
        let AudioProcessorHostError::WorkerFailed { operation, detail } = result else {
            panic!("typed lifetime failure");
        };
        assert_eq!(operation, "native reader lifetime");
        assert!(detail.contains("original admission"));
        assert!(detail.contains("cancel failure"));
        assert!(detail.contains("join failure"));
    }
}
