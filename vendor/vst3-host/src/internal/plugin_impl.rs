//! Internal VST3 plugin implementation
use crate::internal::sdk_enum_i32;

use crate::{
    audio::{
        AudioBuffers, AudioBusBuffer, AudioBusConfig, AudioBusLayout, BusAudioBuffers,
        ProcessMusicalReference, ProcessTempoChange,
    },
    error::{Error, MusicalTimeError, NativeEventError, NativeParameterError, Result},
    midi::{MidiChannel, MidiEvent, PluginEvent},
    parameters::{Parameter, ParameterChange},
    plugin::{
        decode_state_snapshot, encode_state_snapshot, PluginInfo, PluginInternal, StateContext,
        StateSnapshot,
    },
};
use crossbeam_queue::ArrayQueue;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use vst3::Steinberg::Vst::BusDirections_::*;
use vst3::Steinberg::Vst::Event_::EventTypes_::*;
use vst3::Steinberg::Vst::MediaTypes_::*;
use vst3::Steinberg::{
    IPlugView, IPlugViewContentScaleSupport, IPlugViewContentScaleSupportTrait, IPlugViewTrait,
};
use vst3::{ComPtr, ComWrapper, Interface, Steinberg::Vst::*, Steinberg::*};

#[cfg(target_os = "linux")]
use super::com_implementations::RunLoopRegistry;
use super::{
    com_implementations::{
        create_event_list, create_host_application_with_interfaces, create_host_plug_frame,
        create_memory_stream_from_with_metadata, create_memory_stream_with_metadata,
        create_state_restore_stream, ActiveNoteEventList, ComponentHandler, ConnectionPair,
        HostApplication, HostEventList, HostPlugFrame, ParameterChanges,
        PendingParameterProjection, StreamStateType, MAX_EDITOR_FEEDBACK, MAX_QUEUED_EVENTS,
    },
    editor_attachment::EditorAttachment,
    module_loader::{load_module, VstModule},
};

// The SDK's DefaultEnumType is i32 on Windows and u32 on Unix. Normalize only
// these native bit masks; removing casts based on Unix lint breaks Windows.
#[cfg_attr(
    not(target_os = "windows"),
    expect(
        clippy::unnecessary_cast,
        reason = "SDK plain-enum signedness differs between Windows and Unix"
    )
)]
mod sdk_flag_bits {
    use vst3::Steinberg::Vst::{BusInfo_, ProcessContext_};

    pub(super) const DEFAULT_BUS_ACTIVE: u32 = BusInfo_::BusFlags_::kDefaultActive as u32;
    pub(super) const CONTINUOUS_TIME_VALID: u32 =
        ProcessContext_::StatesAndFlags_::kContTimeValid as u32;
    pub(super) const TEMPO_VALID: u32 = ProcessContext_::StatesAndFlags_::kTempoValid as u32;
    pub(super) const PROJECT_MUSIC_VALID: u32 =
        ProcessContext_::StatesAndFlags_::kProjectTimeMusicValid as u32;
}

/// Cap on the buffered output MIDI a plugin emits, so a host that never polls can't grow it
/// forever. The buffer is pre-reserved to this size so steady-state pushes never reallocate.
const MAX_OUTPUT_MIDI: usize = 4096;

/// Cap on simultaneously tracked `note_on` ids (see `PluginImpl::active_notes`). Far above any
/// real polyphony, and bounds a caller that starts notes it never releases.
const MAX_TRACKED_NOTES: usize = 1024;

/// Default pending parameter capacity and maximum legacy editor replay size.
/// The queue's only drain is `process()`, which returns early while the plugin isn't processing —
/// so a host whose stream keeps running after `stop_processing`, or one automating parameters
/// before playback starts, would otherwise grow it forever and then flood a single block with the
/// whole backlog. The sibling of `MAX_QUEUED_EVENTS` on the MIDI side: pre-reserved so the audio
/// path never reallocates. Changes past the cap refuse before controller mutation.
const MAX_PENDING_PARAM_CHANGES: usize = 4096;
const MIDI_CONTROLLER_COUNT: usize = ControllerNumbers_::kCtrlProgramChange as usize + 1;
const MIDI_CHANNEL_COUNT: usize = 16;
const MAX_OUTPUT_PARAMETER_FEEDBACK: usize = 4096;

/// Cap on the event-input buses consulted when building the MIDI-mapping table. That table is
/// dense — `buses × MIDI_CHANNEL_COUNT × MIDI_CONTROLLER_COUNT` entries — so the bus count a
/// plugin reports is a multiplier on a host allocation and on a burst of controller COM calls.
/// One event input is the norm; 32 is far past any real plugin, and mirrors the `MAX_*` caps on
/// every other plugin-sized host buffer.
const MAX_MIDI_MAPPING_BUSES: usize = 32;

/// Default capacity for parameter values waiting to be mirrored into `IEditController` (see
/// `PluginImpl::deferred_controller_sync`). Bounded so a host that never services the plugin
/// cannot grow it. Backpressure refuses new input; an earlier accepted value may
/// belong to a different parameter and must never be evicted.
const MAX_DEFERRED_CONTROLLER_SYNC: usize = 4096;

fn admit_parameter_change(
    pending_count: usize,
    capacity: usize,
    id: u32,
    value: f64,
    sample_offset: i32,
) -> Result<ParameterChange> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(Error::NativeParameter(NativeParameterError::InvalidValue));
    }
    if sample_offset < 0 {
        return Err(Error::NativeParameter(
            NativeParameterError::InvalidSampleOffset,
        ));
    }
    if pending_count >= capacity {
        return Err(Error::NativeParameter(NativeParameterError::InputCapacity));
    }
    Ok(ParameterChange {
        id,
        value,
        sample_offset,
    })
}

pub(crate) fn parameter_staging_growth_bytes(events: usize) -> Result<usize> {
    use crate::audio::processing_resources::{add, array};
    let vector = array::<ParameterChange>(events.saturating_sub(MAX_PENDING_PARAM_CHANGES))?;
    let queue = ArrayQueue::<(u32, f64)>::buffer_layout_for_capacity(
        events.saturating_sub(MAX_DEFERRED_CONTROLLER_SYNC),
    )
    .map_err(|_| Error::NativeParameter(NativeParameterError::ControllerCapacity))?;
    add(vector, queue.size())
}

#[derive(Default)]
struct MidiMappingCache {
    buses: usize,
    assignments: Vec<Option<u32>>,
}

/// Which controller-derived caches a `restartComponent` or host notification left stale.
///
/// Rebuilding either one is a burst of `IEditController` calls, which belong to the main-thread
/// domain — but notifications arrive on whichever thread the plugin chose. So an off-control
/// thread only records what went stale here, and the next control-thread entry point rebuilds.
#[derive(Default, Clone, Copy)]
struct DirtyCaches {
    midi_mapping: bool,
    program_change: bool,
}

impl MidiMappingCache {
    fn index(&self, bus: i32, channel: i16, controller: u16) -> Option<usize> {
        let bus = usize::try_from(bus).ok()?;
        let channel = usize::try_from(channel).ok()?;
        let controller = usize::from(controller);
        (bus < self.buses && channel < MIDI_CHANNEL_COUNT && controller < MIDI_CONTROLLER_COUNT)
            .then_some((bus * MIDI_CHANNEL_COUNT + channel) * MIDI_CONTROLLER_COUNT + controller)
    }

    fn get(&self, bus: i32, channel: i16, controller: u16) -> Option<u32> {
        self.index(bus, channel, controller)
            .and_then(|index| self.assignments[index])
    }
}

/// How many event-input buses the MIDI-mapping table covers, given the count a plugin reports.
/// Negative counts read as none, and the total is capped at [`MAX_MIDI_MAPPING_BUSES`].
fn midi_mapping_bus_count(reported: i32) -> usize {
    (reported.max(0) as usize).min(MAX_MIDI_MAPPING_BUSES)
}

mod program_routing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessingSampleSize {
    F32,
    F64,
}

impl ProcessingSampleSize {
    fn symbolic(self) -> i32 {
        match self {
            Self::F32 => sdk_enum_i32(SymbolicSampleSizes_::kSample32),
            Self::F64 => sdk_enum_i32(SymbolicSampleSizes_::kSample64),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EventBusActivation {
    role: crate::audio::NativeEventBusRole,
    channel_count: usize,
    active: bool,
}

#[derive(Default)]
struct BusActivationState {
    audio_inputs: Vec<bool>,
    audio_outputs: Vec<bool>,
    event_inputs: Vec<EventBusActivation>,
    event_outputs: Vec<EventBusActivation>,
    event_readiness: Option<std::result::Result<(), NativeEventError>>,
}

/// Internal plugin implementation that handles all VST3 COM interactions
pub struct PluginImpl {
    // Dependent interfaces are released before the parent anchors below.
    processor: ComPtr<IAudioProcessor>,
    /// True when the component and controller are the same object (single-component
    /// plugin). Then `IComponent::setState` already restores the controller, and calling
    /// `setComponentState` on top of it would double-apply and corrupt parameters.
    single_component: bool,

    // Plugin metadata
    pub(crate) info: PluginInfo,
    pub(crate) compatibility: Vec<crate::discovery::ClassCompatibility>,

    // Processing state
    is_active: bool,
    is_processing: bool,
    sample_rate: f64,
    block_size: usize,
    /// The configuration the plugin's last successful `setupProcessing` carried, so
    /// `start_processing` can tell a re-start (nothing to do) from a configuration change
    /// (which has to be applied while the component is inactive). `None` until the first setup.
    applied_setup: Option<AppliedSetup>,
    /// Transport tempo (BPM) advertised in the host `ProcessContext`.
    tempo: f64,
    /// Time signature numerator advertised in the host `ProcessContext`.
    time_sig_numerator: i32,
    /// Time signature denominator advertised in the host `ProcessContext`.
    time_sig_denominator: i32,
    /// Whether the transport is playing (the `kPlaying` flag in `ProcessContext.state`).
    playing: bool,
    /// Real-time vs offline processing, baked into `ProcessSetup`/`process_data` at setup.
    process_mode: crate::plugin::ProcessMode,
    /// Optional VST3 3.7 declaration of exactly which ProcessContext fields the processor reads.
    /// `None` is the safe legacy path for older processors and advertises the historical context.
    process_context_requirements: Option<u32>,
    /// Current IPrefetchableSupport value, or `None` for pre-3.6 processors.
    prefetchable_support: Option<u32>,
    sample_size: ProcessingSampleSize,
    bus_activation: BusActivationState,
    /// Monotonic allocator for per-voice note ids (note_on); 0/-1 reserved for "unset".
    next_note_id: i32,
    // `(note_id, channel, pitch)` for notes started via `note_on`, so `note_off` can address the
    // release by pitch as well as by id. Pre-reserved and capped, so tracking never allocates on
    // the audio thread and a caller that never releases its notes can't grow it without bound.
    active_notes: Vec<(i32, i16, i16)>,
    /// Counts ordinary (noteId = -1) note-ons by channel/pitch. Fixed-size so MIDI tracking
    /// never allocates on the device callback.
    ordinary_note_counts: [u16; MIDI_CHANNEL_COUNT * 128],

    // Controller-derived routing tables. Both are built outside process() and only read from
    // the callback; `restartComponent` merely records invalidation flags atomically.
    midi_mapping_cache: MidiMappingCache,
    dirty_caches: DirtyCaches,
    unit_cache: Mutex<Option<Vec<crate::plugin::PluginUnit>>>,

    // Host data structures
    process_data: Option<Box<HostProcessData>>,
    processing_resource_bounds: Option<crate::audio::ProcessingResourceBounds>,
    load_preparation: crate::host::PluginLoadPreparation,
    component_handler: Option<ComWrapper<ComponentHandler>>,
    connection: Option<ConnectionPair>,

    // Parameter changes queued by the host (set_parameter / automation) to be fed into the
    // processor's input parameter queue at the start of the next process() block. Serialized
    // with process() by the caller's &mut access, so a plain Vec (no lock) is sufficient.
    // Pre-reserved to the installed automation bound or the standalone default.
    pending_param_changes: Vec<ParameterChange>,
    // Parameter edits the plugin's *own editor* reported via `IComponentHandler::performEdit`,
    // after `process()` has routed them into the processor's input queue. Drained by the host
    // via `get_parameter_changes()` to update its UI. Separate from the raw performEdit sink
    // (`component_handler.parameter_changes`) so feeding the DSP and updating the display are
    // not two consumers racing to drain the same buffer.
    gui_param_changes_for_host: Arc<Mutex<Vec<(u32, f64)>>>,
    // Processor-originated output parameter points. Bounded and lock-free: process() pushes,
    // the host/UI drains through get_parameter_changes().
    output_param_feedback: Arc<ArrayQueue<(u32, f64)>>,
    // Parameter values that reached the processor queue from a thread that must not call
    // `IEditController` (the audio callback, via the playback handles). Bounded, lock-free and
    // backpressured; the control-thread service paths drain it into setParamNormalized so the
    // plugin's own editor, get_parameter/format_parameter and saved state track the DSP.
    deferred_controller_sync: ArrayQueue<(u32, f64)>,

    // Event handling
    input_events: ComWrapper<HostEventList>,
    output_events: ComWrapper<HostEventList>,
    // Holds a block's queued input events while `process` distributes them over the block's
    // chunks: each chunk is staged into `input_events` with only the events that fall inside it.
    // Pre-reserved to MAX_QUEUED_EVENTS (the input list's own cap), so splitting a block never
    // allocates on the audio thread.
    chunk_events: Vec<Option<PluginEvent>>,
    // MIDI the plugin has emitted (captured from output_events after each process block,
    // converted to MidiEvent), buffered for the host to poll. A lock-free bounded queue so the
    // audio thread can push without locking and a UI thread can drain concurrently; when full
    // the oldest event is dropped (bounded memory if the host never polls).
    output_events_owned: Arc<ArrayQueue<PluginEvent>>,

    // Plugin view
    native_editor_owner: crate::plugin::NativeEditorAttachmentOwner,
    plugin_view: EditorAttachment,
    editor_scale_factor: f32,

    // Editor resize plumbing: the IPlugFrame handed to the plugin's view, and the slot it
    // writes requested sizes into (drained via take_editor_resize_request).
    plug_frame: ComWrapper<HostPlugFrame>,
    editor_resize: Arc<Mutex<Option<(i32, i32)>>>,
    // Editor-scoped Linux IRunLoop registrations (fd handlers +
    // timers), serviced on the host UI thread via `service_run_loop`.
    #[cfg(target_os = "linux")]
    run_loop: Arc<Mutex<RunLoopRegistry>>,

    // Rust drops fields in declaration order. Release processor, connection points
    // and views before their parent objects, while module code and host context live.
    controller: Option<ComPtr<IEditController>>,
    component: ComPtr<IComponent>,

    // VST3 module handle (kept alive). Declared after every plugin-side COM reference above so
    // those are released while the module's vtables still exist, and before `_host_app` below.
    _module: Box<dyn VstModule>,

    // Instance context remains distinct from shared factory services. Keep it
    // alive through module teardown; native components may retain or borrow it.
    _host_app: ComWrapper<HostApplication>,

    // Thread which initialized the component/controller. Lifecycle-sensitive restart handling
    // and controller cache refresh must return to this thread.
    control_thread: ThreadId,
}

pub(crate) fn host_process_data_layout() -> std::alloc::Layout {
    std::alloc::Layout::new::<HostProcessData>()
}

// Processing data structure
struct HostProcessData {
    process_data: ProcessData,
    sample_buffers: HostSampleBuffers,
    input_bus_buffers: Vec<AudioBusBuffers>,
    output_bus_buffers: Vec<AudioBusBuffers>,
    process_context: ProcessContext,
    process_context_requirements: Option<u32>,
    transport_tempo: f64,
    musical_reference: Option<crate::audio::ProcessMusicalReference>,
    active_note_events: ComWrapper<ActiveNoteEventList>,
    input_param_changes: ComWrapper<ParameterChanges>,
    automation_input: Option<ComWrapper<super::automation_input::AutomationInput>>,
    output_param_changes: super::automation_output::NativeParameterOutput,
    // Preallocated channel-pointer arrays, built once in prepare_buffers. The audio buffers'
    // addresses are stable after allocation, so process() reuses these instead of rebuilding
    // them every block — keeping the steady-state audio path allocation-free.
}

impl<T> TypedSampleBuffers<T> {
    fn visit_owned_storage(
        &self,
        visitor: &mut dyn crate::host_storage::HostStorageVisitor,
    ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
        use crate::host_storage::HostStorageRef;
        visitor.visit(HostStorageRef::vector(&self.inputs)?)?;
        for channel in &self.inputs {
            visitor.visit(HostStorageRef::vector(channel)?)?;
        }
        visitor.visit(HostStorageRef::vector(&self.outputs)?)?;
        for channel in &self.outputs {
            visitor.visit(HostStorageRef::vector(channel)?)?;
        }
        visitor.visit(HostStorageRef::vector(&self.input_channel_ptrs.0)?)?;
        for bus in &self.input_channel_ptrs.0 {
            visitor.visit(HostStorageRef::vector(bus)?)?;
        }
        visitor.visit(HostStorageRef::vector(&self.output_channel_ptrs.0)?)?;
        for bus in &self.output_channel_ptrs.0 {
            visitor.visit(HostStorageRef::vector(bus)?)?;
        }
        Ok(())
    }
}

impl HostProcessData {
    fn bind_audio_io(&mut self) {
        fn rows_ptr<T>(rows: &mut [T]) -> *mut T {
            if rows.is_empty() {
                ptr::null_mut()
            } else {
                rows.as_mut_ptr()
            }
        }

        self.process_data.numInputs = self.input_bus_buffers.len() as i32;
        self.process_data.numOutputs = self.output_bus_buffers.len() as i32;
        self.process_data.inputs = rows_ptr(&mut self.input_bus_buffers);
        self.process_data.outputs = rows_ptr(&mut self.output_bus_buffers);
        let rows = self
            .input_bus_buffers
            .iter_mut()
            .chain(&mut self.output_bus_buffers);
        match &mut self.sample_buffers {
            HostSampleBuffers::F32(samples) => {
                for (bus, pointers) in rows.zip(
                    samples
                        .input_channel_ptrs
                        .0
                        .iter_mut()
                        .chain(&mut samples.output_channel_ptrs.0),
                ) {
                    bus.__field0.channelBuffers32 = rows_ptr(pointers);
                }
            }
            HostSampleBuffers::F64(samples) => {
                for (bus, pointers) in rows.zip(
                    samples
                        .input_channel_ptrs
                        .0
                        .iter_mut()
                        .chain(&mut samples.output_channel_ptrs.0),
                ) {
                    bus.__field0.channelBuffers64 = rows_ptr(pointers);
                }
            }
        }
    }

    fn visit_owned_storage(
        &self,
        visitor: &mut dyn crate::host_storage::HostStorageVisitor,
    ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
        use crate::host_storage::HostStorageRef;
        visitor.visit(HostStorageRef::vector(&self.input_bus_buffers)?)?;
        visitor.visit(HostStorageRef::vector(&self.output_bus_buffers)?)?;
        match &self.sample_buffers {
            HostSampleBuffers::F32(value) => value.visit_owned_storage(visitor)?,
            HostSampleBuffers::F64(value) => value.visit_owned_storage(visitor)?,
        }
        visitor.visit(HostStorageRef::com(&self.input_param_changes))?;
        self.input_param_changes.visit_owned_storage(visitor)?;
        if let Some(input) = &self.automation_input {
            visitor.visit(HostStorageRef::com(input))?;
            input.visit_owned_storage(visitor)?;
        }
        self.output_param_changes.visit_owned_storage(visitor)?;
        visitor.visit(HostStorageRef::com(&self.active_note_events))?;
        self.active_note_events.visit_owned_storage(visitor)
    }
}

enum CallerAudioBuffers<'a> {
    Flat(&'a mut AudioBuffers),
    Buses(&'a mut BusAudioBuffers),
}

impl CallerAudioBuffers<'_> {
    fn frame_count(&self, fallback: usize) -> usize {
        match self {
            Self::Flat(buffers) => buffers
                .outputs
                .iter()
                .chain(&buffers.inputs)
                .map(Vec::len)
                .next()
                .unwrap_or(fallback),
            Self::Buses(buffers) => buffers
                .outputs
                .iter()
                .chain(&buffers.inputs)
                .flat_map(|bus| &bus.channels)
                .map(Vec::len)
                .next()
                .unwrap_or(buffers.block_size),
        }
    }
}

struct TypedSampleBuffers<T> {
    inputs: Vec<Vec<T>>,
    outputs: Vec<Vec<T>>,
    input_channel_ptrs: SendChannelPtrs<T>,
    output_channel_ptrs: SendChannelPtrs<T>,
}

enum HostSampleBuffers {
    F32(TypedSampleBuffers<f32>),
    F64(TypedSampleBuffers<f64>),
}

/// The processing configuration handed to the plugin by `setupProcessing`, cached so a
/// re-start can tell "nothing changed" (skip setup, the plugin still has it) from "the host
/// reconfigured me" (setup must be re-run, and only while the component is inactive).
#[derive(Debug, Clone, Copy, PartialEq)]
struct AppliedSetup {
    sample_rate: f64,
    block_size: usize,
    /// The VST3 `ProcessModes` value, not the safe enum — this is compared against what was
    /// actually written into `ProcessSetup`.
    process_mode: i32,
    symbolic_sample_size: i32,
}

/// Per-bus channel pointers into the (audio-thread-owned) audio buffers.
///
/// `Send` because the pointers are only ever dereferenced on the one thread that owns the
/// `HostProcessData` (and thus the buffers they point into); the `Plugin` is moved to that
/// thread as a unit. The raw pointers never escape to another thread.
struct SendChannelPtrs<T>(Vec<Vec<*mut T>>);
unsafe impl<T: Send> Send for SendChannelPtrs<T> {}

#[derive(Clone, Copy)]
struct SavedProcessAudioIo {
    num_inputs: i32,
    num_outputs: i32,
    inputs: *mut AudioBusBuffers,
    outputs: *mut AudioBusBuffers,
}

fn hide_audio_io_for_zero_sample(
    process_data: &mut ProcessData,
    frames: usize,
) -> Option<SavedProcessAudioIo> {
    if frames != 0 {
        return None;
    }
    let saved = SavedProcessAudioIo {
        num_inputs: process_data.numInputs,
        num_outputs: process_data.numOutputs,
        inputs: process_data.inputs,
        outputs: process_data.outputs,
    };
    process_data.numInputs = 0;
    process_data.numOutputs = 0;
    process_data.inputs = ptr::null_mut();
    process_data.outputs = ptr::null_mut();
    Some(saved)
}

fn restore_process_audio_io(process_data: &mut ProcessData, saved: Option<SavedProcessAudioIo>) {
    if let Some(saved) = saved {
        process_data.numInputs = saved.num_inputs;
        process_data.numOutputs = saved.num_outputs;
        process_data.inputs = saved.inputs;
        process_data.outputs = saved.outputs;
    }
}

fn build_typed_sample_buffers_bounded<T: Default>(
    bounds: crate::audio::ProcessingResourceBounds,
    block_size: usize,
    input_buses: &[AudioBusBuffers],
    input_active: &[bool],
    output_buses: &[AudioBusBuffers],
    output_active: &[bool],
) -> Result<TypedSampleBuffers<T>> {
    use crate::audio::processing_resources::{add, samples, vector};
    bounds.frames(block_size)?;
    bounds.buses(input_buses.len())?;
    bounds.buses(output_buses.len())?;
    let mut declared = 0;
    for bus in input_buses.iter().chain(output_buses) {
        let channels = bus.numChannels.max(0) as usize;
        bounds.channels(channels)?;
        declared = add(declared, channels)?;
        bounds.total(declared)?;
    }
    let side =
        |buses: &[AudioBusBuffers], active: &[bool]| -> Result<(Vec<Vec<T>>, SendChannelPtrs<T>)> {
            let mut active_channels = 0;
            for (i, bus) in buses.iter().enumerate() {
                if active.get(i).copied().unwrap_or(false) {
                    active_channels = add(active_channels, bus.numChannels.max(0) as usize)?;
                }
            }
            let mut buffers = samples(active_channels, block_size)?;
            let mut pointers = vector(buses.len())?;
            let mut next = 0;
            for (i, bus) in buses.iter().enumerate() {
                let channels = bus.numChannels.max(0) as usize;
                let mut row = vector(channels)?;
                for _ in 0..channels {
                    if active.get(i).copied().unwrap_or(false) {
                        row.push(buffers[next].as_mut_ptr());
                        next += 1;
                    } else {
                        row.push(ptr::null_mut());
                    }
                }
                pointers.push(row);
            }
            Ok((buffers, SendChannelPtrs(pointers)))
        };
    let (inputs, input_channel_ptrs) = side(input_buses, input_active)?;
    let (outputs, output_channel_ptrs) = side(output_buses, output_active)?;
    Ok(TypedSampleBuffers {
        inputs,
        outputs,
        input_channel_ptrs,
        output_channel_ptrs,
    })
}

fn build_typed_sample_buffers<T: Default + Clone>(
    block_size: usize,
    input_buses: &[AudioBusBuffers],
    input_active: &[bool],
    output_buses: &[AudioBusBuffers],
    output_active: &[bool],
) -> TypedSampleBuffers<T> {
    fn side<T: Default + Clone>(
        block_size: usize,
        buses: &[AudioBusBuffers],
        active: &[bool],
    ) -> (Vec<Vec<T>>, SendChannelPtrs<T>) {
        let channel_count: usize = buses
            .iter()
            .zip(active.iter().copied().chain(std::iter::repeat(false)))
            .filter(|(_, active)| *active)
            .map(|(bus, _)| bus.numChannels.max(0) as usize)
            .sum();
        let mut buffers = vec![vec![T::default(); block_size]; channel_count];
        let mut next_channel = 0usize;
        let mut pointers = Vec::with_capacity(buses.len());
        for (index, bus) in buses.iter().enumerate() {
            let channels = bus.numChannels.max(0) as usize;
            let mut bus_pointers = Vec::with_capacity(channels);
            if active.get(index).copied().unwrap_or(false) {
                for _ in 0..channels {
                    bus_pointers.push(buffers[next_channel].as_mut_ptr());
                    next_channel += 1;
                }
            } else {
                // VST3 requires the host to supply the channel-buffer *array* for every bus
                // whether or not the bus is active; only the sample addresses inside it may be
                // null while a bus is inactive. `numChannels` stays as reported, so a plugin
                // that walks the array sees the shape it expects.
                bus_pointers.resize(channels, ptr::null_mut());
            }
            pointers.push(bus_pointers);
        }
        (buffers, SendChannelPtrs(pointers))
    }

    let (inputs, input_channel_ptrs) = side(block_size, input_buses, input_active);
    let (outputs, output_channel_ptrs) = side(block_size, output_buses, output_active);
    TypedSampleBuffers {
        inputs,
        outputs,
        input_channel_ptrs,
        output_channel_ptrs,
    }
}

impl HostSampleBuffers {
    fn input_channel_count(&self) -> usize {
        match self {
            Self::F32(samples) => samples.inputs.len(),
            Self::F64(samples) => samples.inputs.len(),
        }
    }

    fn output_channel_count(&self) -> usize {
        match self {
            Self::F32(samples) => samples.outputs.len(),
            Self::F64(samples) => samples.outputs.len(),
        }
    }

    fn copy_inputs_from(&mut self, inputs: &[Vec<f32>], frame_offset: usize, frames: usize) {
        match self {
            Self::F32(samples) => {
                for (index, destination) in samples.inputs.iter_mut().enumerate() {
                    let source = inputs.get(index);
                    let start = source
                        .map(|source| frame_offset.min(source.len()))
                        .unwrap_or(0);
                    let count = source
                        .map(|source| {
                            frames
                                .min(destination.len())
                                .min(source.len().saturating_sub(start))
                        })
                        .unwrap_or(0);
                    if let Some(source) = source {
                        destination[..count].copy_from_slice(&source[start..start + count]);
                    }
                    let end = frames.min(destination.len());
                    destination[count..end].fill(0.0);
                }
            }
            Self::F64(samples) => {
                for (index, destination) in samples.inputs.iter_mut().enumerate() {
                    let source = inputs.get(index);
                    let start = source
                        .map(|source| frame_offset.min(source.len()))
                        .unwrap_or(0);
                    let count = source
                        .map(|source| {
                            frames
                                .min(destination.len())
                                .min(source.len().saturating_sub(start))
                        })
                        .unwrap_or(0);
                    if let Some(source) = source {
                        for (to, from) in destination[..count]
                            .iter_mut()
                            .zip(&source[start..start + count])
                        {
                            *to = f64::from(*from);
                        }
                    }
                    let end = frames.min(destination.len());
                    destination[count..end].fill(0.0);
                }
            }
        }
    }

    fn copy_inputs_from_buses(
        &mut self,
        inputs: &[AudioBusBuffer],
        frame_offset: usize,
        frames: usize,
        buses: &[AudioBusBuffers],
        active: &[bool],
    ) {
        match self {
            Self::F32(samples) => copy_bus_inputs_to(
                &mut samples.inputs,
                inputs,
                frame_offset,
                frames,
                buses,
                active,
                |sample| sample,
            ),
            Self::F64(samples) => copy_bus_inputs_to(
                &mut samples.inputs,
                inputs,
                frame_offset,
                frames,
                buses,
                active,
                f64::from,
            ),
        }
    }

    fn clear_outputs(&mut self, frames: usize) {
        // Each native call owns only the prefix described by numSamples.
        match self {
            Self::F32(samples) => {
                for channel in &mut samples.outputs {
                    channel[..frames].fill(0.0);
                }
            }
            Self::F64(samples) => {
                for channel in &mut samples.outputs {
                    channel[..frames].fill(0.0);
                }
            }
        }
    }

    fn update_input_silence_flags(
        &self,
        buses: &mut [AudioBusBuffers],
        active: &[bool],
        frames: usize,
    ) {
        match self {
            Self::F32(samples) => {
                update_bus_silence_flags(&samples.inputs, buses, active, frames, |sample| {
                    sample.to_bits() == 0
                })
            }
            Self::F64(samples) => {
                update_bus_silence_flags(&samples.inputs, buses, active, frames, |sample| {
                    sample.to_bits() == 0
                })
            }
        }
    }

    fn copy_outputs_to(
        &self,
        outputs: &mut [Vec<f32>],
        frame_offset: usize,
        frames: usize,
        buses: &[AudioBusBuffers],
        active: &[bool],
    ) {
        match self {
            Self::F32(samples) => {
                copy_bus_outputs_to(
                    &samples.outputs,
                    outputs,
                    frame_offset,
                    frames,
                    buses,
                    active,
                    |sample| sample,
                );
            }
            Self::F64(samples) => {
                copy_bus_outputs_to(
                    &samples.outputs,
                    outputs,
                    frame_offset,
                    frames,
                    buses,
                    active,
                    |sample| sample as f32,
                );
            }
        }
    }

    fn copy_outputs_to_buses(
        &self,
        outputs: &mut [AudioBusBuffer],
        frame_offset: usize,
        frames: usize,
        buses: &[AudioBusBuffers],
        active: &[bool],
    ) {
        match self {
            Self::F32(samples) => copy_bus_outputs_to_buses(
                &samples.outputs,
                outputs,
                frame_offset,
                frames,
                buses,
                active,
                |sample| sample,
            ),
            Self::F64(samples) => copy_bus_outputs_to_buses(
                &samples.outputs,
                outputs,
                frame_offset,
                frames,
                buses,
                active,
                |sample| sample as f32,
            ),
        }
    }
}

fn copy_bus_inputs_to<T: Copy + Default>(
    destinations: &mut [Vec<T>],
    inputs: &[AudioBusBuffer],
    frame_offset: usize,
    frames: usize,
    buses: &[AudioBusBuffers],
    active: &[bool],
    convert: impl Fn(f32) -> T,
) {
    let mut destination_index = 0usize;
    for (bus_index, bus) in buses.iter().enumerate() {
        if !active.get(bus_index).copied().unwrap_or(false) {
            continue;
        }
        let source_bus = inputs.get(bus_index);
        for channel in 0..bus.numChannels.max(0) as usize {
            let Some(destination) = destinations.get_mut(destination_index) else {
                return;
            };
            let source = source_bus.and_then(|bus| bus.channels.get(channel));
            let start = source
                .map(|source| frame_offset.min(source.len()))
                .unwrap_or(0);
            let count = source
                .map(|source| {
                    frames
                        .min(destination.len())
                        .min(source.len().saturating_sub(start))
                })
                .unwrap_or(0);
            if let Some(source) = source {
                for (to, from) in destination[..count]
                    .iter_mut()
                    .zip(&source[start..start + count])
                {
                    *to = convert(*from);
                }
            }
            let clear_end = frames.min(destination.len());
            destination[count..clear_end].fill(T::default());
            destination_index += 1;
        }
    }
}

fn copy_bus_outputs_to_buses<T: Copy>(
    samples: &[Vec<T>],
    outputs: &mut [AudioBusBuffer],
    frame_offset: usize,
    frames: usize,
    buses: &[AudioBusBuffers],
    active: &[bool],
    convert: impl Fn(T) -> f32,
) {
    let mut sample_index = 0usize;
    for (bus_index, bus) in buses.iter().enumerate() {
        let is_active = active.get(bus_index).copied().unwrap_or(false);
        let Some(destination_bus) = outputs.get_mut(bus_index) else {
            return;
        };
        for channel in 0..bus.numChannels.max(0) as usize {
            let Some(destination) = destination_bus.channels.get_mut(channel) else {
                return;
            };
            let start = frame_offset.min(destination.len());
            let clear_count = frames.min(destination.len().saturating_sub(start));
            if !is_active {
                destination[start..start + clear_count].fill(0.0);
                continue;
            }
            let source = samples.get(sample_index + channel);
            let count = source
                .map(|source| clear_count.min(source.len()))
                .unwrap_or(0);
            if let Some(source) = source {
                for (to, from) in destination[start..start + count]
                    .iter_mut()
                    .zip(&source[..count])
                {
                    *to = convert(*from);
                }
            }
            destination[start + count..start + clear_count].fill(0.0);
        }
        if is_active {
            sample_index += bus.numChannels.max(0) as usize;
        }
    }
}

fn channel_mask(channel_count: i32) -> u64 {
    match channel_count.max(0) as u32 {
        0 => 0,
        64.. => u64::MAX,
        count => (1u64 << count) - 1,
    }
}

fn update_bus_silence_flags<T>(
    samples: &[Vec<T>],
    buses: &mut [AudioBusBuffers],
    active: &[bool],
    frames: usize,
    is_positive_zero: impl Fn(&T) -> bool,
) {
    // Only positive zero is equivalent to a channel supplied as silence.
    let mut sample_index = 0usize;
    for (bus_index, bus) in buses.iter_mut().enumerate() {
        let channel_count = bus.numChannels.max(0) as usize;
        if !active.get(bus_index).copied().unwrap_or(false) {
            bus.silenceFlags = channel_mask(bus.numChannels);
            continue;
        }

        let mut computed = 0u64;
        for channel in 0..channel_count {
            if channel < 64
                && samples
                    .get(sample_index + channel)
                    .is_none_or(|samples| samples.iter().take(frames).all(&is_positive_zero))
            {
                computed |= 1u64 << channel;
            }
        }
        bus.silenceFlags = computed;
        sample_index += channel_count;
    }
}

fn prepare_output_silence_flags(buses: &mut [AudioBusBuffers], active: &[bool]) {
    for (index, bus) in buses.iter_mut().enumerate() {
        bus.silenceFlags = if active.get(index).copied().unwrap_or(false) {
            0
        } else {
            channel_mask(bus.numChannels)
        };
    }
}

fn copy_bus_outputs_to<T: Copy>(
    samples: &[Vec<T>],
    outputs: &mut [Vec<f32>],
    frame_offset: usize,
    frames: usize,
    buses: &[AudioBusBuffers],
    active: &[bool],
    convert: impl Fn(T) -> f32,
) {
    let mut sample_index = 0usize;
    let mut destination_index = 0usize;
    for (bus_index, bus) in buses.iter().enumerate() {
        if !active.get(bus_index).copied().unwrap_or(false) {
            continue;
        }
        for channel in 0..bus.numChannels.max(0) as usize {
            let source = samples.get(sample_index + channel);
            let Some(destination) = outputs.get_mut(destination_index) else {
                return;
            };
            let start = frame_offset.min(destination.len());
            let count = source
                .map(|source| {
                    frames
                        .min(source.len())
                        .min(destination.len().saturating_sub(start))
                })
                .unwrap_or(0);
            if let Some(source) = source {
                for (to, from) in destination[start..start + count]
                    .iter_mut()
                    .zip(&source[..count])
                {
                    *to = convert(*from);
                }
            }
            let clear_end = frames.min(destination.len().saturating_sub(start));
            destination[start + count..start + clear_end].fill(0.0);
            destination_index += 1;
        }
        sample_index += bus.numChannels.max(0) as usize;
    }
    for destination in outputs.iter_mut().skip(destination_index) {
        let start = frame_offset.min(destination.len());
        let count = frames.min(destination.len().saturating_sub(start));
        destination[start..start + count].fill(0.0);
    }
}

fn view_rect_size(rect: &ViewRect) -> Result<(i32, i32)> {
    let width = rect
        .right
        .checked_sub(rect.left)
        .filter(|width| *width > 0)
        .ok_or_else(|| Error::Other("plugin editor returned an invalid width".to_string()))?;
    let height = rect
        .bottom
        .checked_sub(rect.top)
        .filter(|height| *height > 0)
        .ok_or_else(|| Error::Other("plugin editor returned an invalid height".to_string()))?;
    Ok((width, height))
}

/// Offer a content scale factor to an editor view.
///
/// `Ok(true)` means the view took the factor. `Ok(false)` means it declined — either it does not
/// implement `IPlugViewContentScaleSupport` at all, or it implements it and answered with a
/// non-success code. Declining is a normal answer, not a failure: JUCE editors implement the
/// interface and return `kResultFalse` on macOS, where the window server already scales the
/// backing store. Treating that as an error takes the editor away from every JUCE plugin, so it
/// never becomes one. Only a nonsensical *request* (non-finite or non-positive) is an error.
unsafe fn set_view_scale_factor(view: &ComPtr<IPlugView>, factor: f32) -> Result<bool> {
    if !factor.is_finite() || factor <= 0.0 {
        return Err(Error::Other(
            "editor scale factor must be finite and greater than zero".to_string(),
        ));
    }
    let Some(scale_support) = view.cast::<IPlugViewContentScaleSupport>() else {
        return Ok(false);
    };
    let result = scale_support.setContentScaleFactor(factor);
    let accepted = result == kResultOk || result == kResultTrue;
    if !accepted {
        log::debug!("plugin declined editor scale factor {factor}: {result:#x}");
    }
    Ok(accepted)
}

/// Fill `event` with the VST3 note event a MIDI note-on maps to, returning whether that message
/// *releases* the note rather than starting it.
///
/// MIDI uses a note-on with velocity 0 as an alias for note-off. VST3 has no running status and
/// no such alias, so the alias has to become a real `kNoteOffEvent`: a zero-velocity
/// `kNoteOnEvent` leaves the plugin holding the voice while the host's own note tracker counts
/// it as released, and `midi_panic` then has nothing left to release it with.
fn write_midi_note_on(event: &mut Event, channel: MidiChannel, note: u8, velocity: u8) -> bool {
    if velocity == 0 {
        write_note_off_event(event, channel, note, 0);
        return true;
    }
    event.r#type = kNoteOnEvent as u16;
    event.__field0.noteOn.channel = channel.as_index() as i16;
    event.__field0.noteOn.pitch = note as i16;
    event.__field0.noteOn.tuning = 0.0;
    event.__field0.noteOn.velocity = velocity as f32 / 127.0;
    event.__field0.noteOn.length = 0;
    event.__field0.noteOn.noteId = -1;
    false
}

/// Fill `event` with a `kNoteOffEvent` for an ordinary (host-untracked) note.
fn write_note_off_event(event: &mut Event, channel: MidiChannel, note: u8, velocity: u8) {
    event.r#type = kNoteOffEvent as u16;
    event.__field0.noteOff.channel = channel.as_index() as i16;
    event.__field0.noteOff.pitch = note as i16;
    event.__field0.noteOff.velocity = velocity as f32 / 127.0;
    event.__field0.noteOff.noteId = -1;
    event.__field0.noteOff.tuning = 0.0;
}

impl PluginImpl {
    fn ensure_control_thread(&self, operation: &str) -> Result<()> {
        if thread::current().id() == self.control_thread {
            Ok(())
        } else {
            Err(Error::Other(format!(
                "{operation} must run on the plugin control thread"
            )))
        }
    }

    fn ensure_stream_size(&self, data: &[u8]) -> Result<()> {
        if data.len() <= super::com_implementations::MAX_STREAM_BYTES {
            Ok(())
        } else {
            Err(Error::Other(format!(
                "plugin data stream is too large ({} bytes, maximum {})",
                data.len(),
                super::com_implementations::MAX_STREAM_BYTES
            )))
        }
    }

    fn check_controller_result(result: tresult, operation: &str) -> Result<()> {
        if result == kResultOk || result == kResultTrue {
            Ok(())
        } else {
            Err(Error::Other(format!("{operation} failed: {result:#x}")))
        }
    }

    /// Configure the transport advertised to the plugin in the host `ProcessContext`.
    ///
    /// Call before processing starts (the values are baked into the context when
    /// `create_process_data` runs during `start_processing`). The musical playhead
    /// (`projectTimeMusic`) derives from `tempo` as the transport advances.
    pub fn set_transport(
        &mut self,
        tempo: f64,
        time_sig_numerator: i32,
        time_sig_denominator: i32,
    ) {
        self.tempo = tempo;
        self.time_sig_numerator = time_sig_numerator;
        self.time_sig_denominator = time_sig_denominator;
    }

    /// Update the transport tempo for the **next** processed block, even while processing is
    /// active: the stored tempo (used to rebuild the context after a reconfigure) and the live
    /// `ProcessContext` both move, and the musical playhead derives from the new tempo.
    #[allow(clippy::unnecessary_cast)]
    fn update_tempo(&mut self, bpm: f64) {
        self.tempo = bpm;
        if let Some(ref mut data) = self.process_data {
            data.transport_tempo = bpm;
            if process_context_needs(
                data.process_context_requirements,
                IProcessContextRequirements_::Flags_::kNeedTempo as u32,
            ) {
                data.process_context.tempo = bpm;
                data.process_context.state |= sdk_flag_bits::TEMPO_VALID;
            }
        }
    }

    /// Update the transport time signature for the **next** processed block, even while
    /// processing is active (stored fields plus the live `ProcessContext`).
    #[allow(clippy::unnecessary_cast)]
    fn update_time_signature(&mut self, numerator: i32, denominator: i32) {
        self.time_sig_numerator = numerator;
        self.time_sig_denominator = denominator;
        if let Some(ref mut data) = self.process_data {
            if process_context_needs(
                data.process_context_requirements,
                IProcessContextRequirements_::Flags_::kNeedTimeSignature as u32,
            ) {
                data.process_context.timeSigNumerator = numerator;
                data.process_context.timeSigDenominator = denominator;
                data.process_context.state |=
                    ProcessContext_::StatesAndFlags_::kTimeSigValid as u32;
            }
        }
    }

    /// Toggle the transport playing state (`kPlaying`) for the **next** processed block, even
    /// while processing is active (stored field plus the live `ProcessContext.state`).
    fn update_playing(&mut self, playing: bool) {
        self.playing = playing;
        if let Some(ref mut data) = self.process_data {
            data.process_context.state = process_context_state(
                data.process_context_requirements,
                playing,
                data.process_context.state,
            );
        }
    }

    /// Apply the host-configured sample rate / block size before processing starts. Called at
    /// load so `setupProcessing` (which runs at `start_processing`) uses the builder's settings
    /// rather than the internal defaults.
    pub fn set_audio_config(&mut self, sample_rate: f64, block_size: usize) {
        self.bus_activation.event_readiness = None;
        self.sample_rate = sample_rate;
        self.block_size = block_size;
    }

    /// Get parameter changes the plugin's editor made (for the host to update its UI).
    ///
    /// Returns edits that `process()` has already routed into the processor's input queue, so
    /// the DSP and the host display stay in sync. (Before processing has started, falls back to
    /// the raw performEdit sink so edits aren't lost.)
    pub fn get_parameter_changes(&self) -> Vec<(u32, f64)> {
        self.drain_deferred_controller_sync();
        let mut changes: Vec<_> =
            crate::plugin::queued_output_prefix(&self.output_param_feedback).collect();
        // Both drains take the elements in place rather than `mem::take`-ing the `Vec`: taking it
        // would leave a zero-capacity buffer behind, so the next block's `append` would
        // reallocate — on the audio thread, for the stash.
        if let Ok(mut stash) = self.gui_param_changes_for_host.lock() {
            if !stash.is_empty() {
                changes.extend(stash.drain(..));
            }
        }
        // Not processing yet (process() hasn't run to move edits into the stash): drain the raw
        // performEdit sink directly so the host UI still reflects editor changes.
        if !self.is_processing {
            if let Some(ref handler) = self.component_handler {
                if let Ok(mut raw_changes) = handler.parameter_changes.lock() {
                    changes.extend(raw_changes.drain(..));
                }
            }
        }
        changes
    }

    /// Apply parameter values that were queued off the control thread to `IEditController`.
    /// A no-op anywhere but the control thread, so the audio path never reaches the controller.
    fn drain_deferred_controller_sync(&self) {
        if thread::current().id() != self.control_thread {
            return;
        }
        service_controller_parameter_prefix(&self.controller, &self.deferred_controller_sync);
    }

    fn ensure_controller_parameters_ready(&self) -> Result<()> {
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::NativeParameter(
                NativeParameterError::ControllerPending,
            ));
        }
        Ok(())
    }

    /// Rebuild whichever controller-derived caches were marked stale off the control thread,
    /// and apply parameter values queued for the controller from the same place. A no-op
    /// anywhere but the control thread; both halves are `IEditController` traffic.
    fn service_control_thread_caches(&mut self) {
        if thread::current().id() != self.control_thread {
            return;
        }
        self.drain_deferred_controller_sync();
        if self
            ._host_app
            .consumes_plugin_interface(crate::PluginInterface::MidiMapping)
            && std::mem::take(&mut self.dirty_caches.midi_mapping)
        {
            self.refresh_midi_mapping_cache();
        }
        if self
            ._host_app
            .consumes_plugin_interface(crate::PluginInterface::UnitInfo)
            && (std::mem::take(&mut self.dirty_caches.program_change)
                || self
                    .component_handler
                    .as_ref()
                    .is_some_and(|handler| !handler.program_routes_observed()))
        {
            self.refresh_program_change_cache();
        }
    }

    fn refresh_midi_mapping_cache(&mut self) {
        if !self
            ._host_app
            .consumes_plugin_interface(crate::PluginInterface::MidiMapping)
        {
            return;
        }
        let buses = unsafe {
            midi_mapping_bus_count(
                self.component
                    .getBusCount(sdk_enum_i32(kEvent), sdk_enum_i32(kInput)),
            )
        };
        let Some(mapping) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IMidiMapping>())
        else {
            self.midi_mapping_cache = MidiMappingCache::default();
            return;
        };
        let cache = &mut self.midi_mapping_cache;
        cache.buses = buses;
        let count = buses * MIDI_CHANNEL_COUNT * MIDI_CONTROLLER_COUNT;
        cache
            .assignments
            .reserve_exact(count.saturating_sub(cache.assignments.len()));
        cache.assignments.resize(count, None);
        cache.assignments.fill(None);
        unsafe {
            for bus in 0..buses {
                for channel in 0..MIDI_CHANNEL_COUNT {
                    for controller in 0..MIDI_CONTROLLER_COUNT {
                        let mut id = 0;
                        if mapping.getMidiControllerAssignment(
                            bus as i32,
                            channel as i16,
                            controller as CtrlNumber,
                            &mut id,
                        ) == kResultOk
                        {
                            let index = (bus * MIDI_CHANNEL_COUNT + channel)
                                * MIDI_CONTROLLER_COUNT
                                + controller;
                            cache.assignments[index] = Some(id);
                        }
                    }
                }
            }
        }
    }

    fn refresh_program_change_cache(&mut self) -> bool {
        if !self
            ._host_app
            .consumes_plugin_interface(crate::PluginInterface::UnitInfo)
        {
            return true;
        }
        let Some(handler) = self.component_handler.as_ref() else {
            return false;
        };
        *self
            .unit_cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
        match program_routing::refresh(
            handler,
            self.controller.as_ref(),
            &self.bus_activation.event_inputs,
        ) {
            Ok(_) => true,
            Err(error) => {
                log::warn!("VST3 program routing observation failed: {error}");
                false
            }
        }
    }

    fn bounded_audio_bus_layout(
        &self,
        bounds: crate::audio::ProcessingResourceBounds,
    ) -> Result<AudioBusLayout> {
        let data = self
            .process_data
            .as_ref()
            .ok_or_else(|| Error::Other("Process data not initialized".to_owned()))?;
        bounds.buses(data.input_bus_buffers.len())?;
        bounds.buses(data.output_bus_buffers.len())?;
        let mut total = 0;
        for bus in data
            .input_bus_buffers
            .iter()
            .chain(&data.output_bus_buffers)
        {
            let channels = bus.numChannels.max(0) as usize;
            bounds.channels(channels)?;
            total = crate::audio::processing_resources::add(total, channels)?;
            bounds.total(total)?;
        }
        let side = |buses: &[AudioBusBuffers], active: &[bool]| -> Result<Vec<AudioBusConfig>> {
            let mut result = crate::audio::processing_resources::vector(buses.len())?;
            for (index, bus) in buses.iter().enumerate() {
                result.push(AudioBusConfig {
                    channel_count: bus.numChannels.max(0) as usize,
                    active: active.get(index).copied().unwrap_or(false),
                });
            }
            Ok(result)
        };
        Ok(AudioBusLayout {
            inputs: side(&data.input_bus_buffers, &self.bus_activation.audio_inputs)?,
            outputs: side(&data.output_bus_buffers, &self.bus_activation.audio_outputs)?,
        })
    }

    // A native failure never authenticates its output, even when the plugin
    // wrote a plausible mask. Keep this rule identical for owned inventories
    // and the stopped fixed-frame observation; callers own their census bounds.
    fn query_audio_bus_arrangement(
        &self,
        direction: i32,
        index: i32,
    ) -> Result<crate::audio::SpeakerArrangement> {
        let mut arrangement = 0u64;
        // SAFETY: all callers use a live processor and a direction-local index
        // from that direction's native census, with valid scalar output storage.
        let status = unsafe {
            self.processor
                .getBusArrangement(direction, index, &mut arrangement)
        };
        if status != kResultOk {
            let direction = if direction == sdk_enum_i32(kInput) {
                "input"
            } else {
                "output"
            };
            return Err(Error::InterfaceError(format!(
                "getBusArrangement failed: direction={direction} index={index} status={status:#x}"
            )));
        }
        Ok(crate::audio::SpeakerArrangement::from_raw(arrangement))
    }

    fn bounded_bus_arrangements(
        &self,
        bounds: crate::audio::ProcessingResourceBounds,
    ) -> Result<crate::audio::BusArrangements> {
        let side = |direction: i32| -> Result<Vec<crate::audio::SpeakerArrangement>> {
            let count = unsafe { self.component.getBusCount(sdk_enum_i32(kAudio), direction) };
            let mut result =
                crate::audio::processing_resources::vector(bounds.native_buses(count)?)?;
            for index in 0..count {
                result.push(self.query_audio_bus_arrangement(direction, index)?);
            }
            Ok(result)
        };
        Ok(crate::audio::BusArrangements {
            inputs: side(sdk_enum_i32(kInput))?,
            outputs: side(sdk_enum_i32(kOutput))?,
        })
    }

    unsafe fn initial_load_buses(
        component: &ComPtr<IComponent>,
        preparation: crate::host::PluginLoadPreparation,
        bounds: Option<crate::audio::ProcessingResourceBounds>,
    ) -> Result<BusActivationState> {
        if preparation == crate::host::PluginLoadPreparation::Deferred {
            Ok(BusActivationState::default())
        } else if bounds.is_some() {
            Self::activate_default_buses_with_bounds(component, bounds)
        } else {
            Self::activate_default_buses(component)
        }
    }
    fn finish_load_preparation(&mut self) -> Result<()> {
        self.validate_process_mode(self.process_mode)?;
        if self.load_preparation == crate::host::PluginLoadPreparation::Deferred {
            return Ok(());
        }
        unsafe {
            self.negotiate_default_bus_arrangements()?;
        }
        if let Err(error) = self.setup_processing() {
            if matches!(&error, Error::ProcessingResources(_)) {
                return Err(error);
            }
            log::warn!("setupProcessing failed at load ({error}); deferring to start_processing");
        } else if let Err(error) = self.activate() {
            log::warn!(
                "Component activation failed at load ({error}); deferring to start_processing"
            );
        }
        Ok(())
    }

    /// Load a VST3 plugin from the given path
    pub fn load(path: &std::path::Path, interfaces: crate::PluginInterfaceSupport) -> Result<Self> {
        Self::load_with_class(path, None, interfaces)
    }

    /// Load a specific current or moduleinfo-retired audio class from a VST3 bundle.
    pub fn load_class(
        path: &std::path::Path,
        requested_class_id: &str,
        interfaces: crate::PluginInterfaceSupport,
    ) -> Result<Self> {
        Self::load_with_class(path, Some(requested_class_id), interfaces)
    }

    fn load_with_class(
        path: &std::path::Path,
        requested_class_id: Option<&str>,
        interfaces: crate::PluginInterfaceSupport,
    ) -> Result<Self> {
        Self::load_with_config(
            path,
            requested_class_id,
            interfaces,
            None,
            None,
            crate::host::PluginLoadPreparation::Eager,
            crate::plugin::ProcessMode::Realtime,
        )
    }

    pub(crate) fn load_with_preparation(
        path: &std::path::Path,
        requested_class_id: Option<&str>,
        interfaces: crate::PluginInterfaceSupport,
        config: crate::audio::AudioConfig,
        bounds: Option<crate::audio::ProcessingResourceBounds>,
        preparation: crate::host::PluginLoadPreparation,
        initial_process_mode: crate::plugin::ProcessMode,
    ) -> Result<Self> {
        if let Some(bounds) = bounds {
            bounds.frames(config.block_size)?;
        }
        Self::load_with_config(
            path,
            requested_class_id,
            interfaces,
            Some(config),
            bounds,
            preparation,
            initial_process_mode,
        )
    }

    fn load_with_config(
        path: &std::path::Path,
        requested_class_id: Option<&str>,
        interfaces: crate::PluginInterfaceSupport,
        processing: Option<crate::audio::AudioConfig>,
        bounds: Option<crate::audio::ProcessingResourceBounds>,
        preparation: crate::host::PluginLoadPreparation,
        initial_process_mode: crate::plugin::ProcessMode,
    ) -> Result<Self> {
        let native_editor_owner = crate::plugin::NativeEditorAttachmentOwner::issue()?;
        let requested_class_id = requested_class_id
            .map(|requested| -> Result<String> {
                crate::internal::utils::parse_class_uid(requested).ok_or_else(|| {
                    Error::PluginLoadFailed(
                        "class id must be exactly 32 hexadecimal characters".to_string(),
                    )
                })?;
                Ok(requested.to_ascii_uppercase())
            })
            .transpose()?;
        // A file is authoritative. The runtime compatibility class is queried only when the
        // bundle has no moduleinfo.json.
        let module_info = crate::internal::module_info::read(path)?;

        unsafe {
            log::info!("=== PLUGIN LOADING START ===");
            log::info!("Loading plugin from: {}", path.display());

            // Instance services are distinct from the factory context. Declare
            // first so every failed construction keeps them alive through unload.
            let host_app = create_host_application_with_interfaces(interfaces);
            let host_ctx = host_app.to_com_ptr::<IHostApplication>();
            let context = host_ctx
                .as_ref()
                .map(|p| p.as_ptr() as *mut FUnknown)
                .unwrap_or(ptr::null_mut());

            // Load before plugin-side COM owners, but after instance services. Everything
            // below lives in the module's address space, and the COM teardown
            // (whether via `InitializedComponent` or `Drop for PluginImpl`) must complete before
            // the module unmaps.
            log::debug!("Step 1: Loading VST3 module...");
            let module = load_module(path)?;
            log::debug!("VST3 module loaded successfully");

            // Get factory from module
            log::debug!("Step 2: Getting factory from module...");
            let factory_ptr = module.get_factory()?;
            log::debug!("Factory obtained, ptr: {:?}", factory_ptr);
            if factory_ptr.is_null() {
                return Err(Error::PluginLoadFailed(
                    "GetPluginFactory returned null".to_string(),
                ));
            }

            log::debug!("Step 3: Wrapping factory in ComPtr...");
            let factory = ComPtr::<IPluginFactory>::from_raw(factory_ptr).ok_or_else(|| {
                Error::PluginLoadFailed("Failed to create factory ComPtr".to_string())
            })?;
            log::debug!("Factory wrapped successfully");

            let compatibility = match module_info.as_ref() {
                Some(module_info) => module_info.compatibility.clone(),
                None => crate::internal::module_info::read_factory_compatibility(&factory)?,
            };
            let target_class_id = match requested_class_id.as_deref() {
                Some(requested) if module_info.is_some() => Some(
                    module_info
                        .as_ref()
                        .and_then(|module_info| module_info.resolve_class_id(requested))
                        .ok_or_else(|| {
                            Error::PluginLoadFailed(format!(
                                "class id {requested} is not declared by {}",
                                path.display()
                            ))
                        })?
                        .to_string(),
                ),
                Some(requested) => Some(
                    crate::internal::module_info::resolve_factory_audio_class_id(
                        &factory,
                        &compatibility,
                        requested,
                    )?,
                ),
                None => None,
            };

            // Find and create the audio component
            log::debug!("Step 4: Creating audio component...");
            let (component, class_index) =
                Self::create_component(&factory, target_class_id.as_deref())?;
            log::debug!("Component created successfully (class index {class_index})");

            // Initialize component with a host-application context. Passing null here
            // crashes plugins that query the host (u-he, Waves, ...); see HostApplication.
            log::debug!("Step 5: Initializing component...");
            let init_result = component.initialize(context);
            if init_result != kResultOk {
                // A component that failed to initialize must NOT be terminated (terminate pairs
                // with a *successful* initialize), and must certainly not be driven on through
                // activateBus/setActive/process — so bail before anything else touches it. The
                // ComPtr releases it here and the module unloads as this frame unwinds.
                return Err(Error::PluginLoadFailed(format!(
                    "IComponent::initialize failed: {init_result:#x}"
                )));
            }
            log::debug!("Component initialized with result: {init_result:#x}");

            // The component is live from here: it may have spawned threads and registered
            // callbacks, so every failure below has to run the full ordered teardown before the
            // module unloads. The guard does that until the finished `PluginImpl` takes over.
            let mut initialized = InitializedComponent::new(component.clone());

            // VST3 3.7 requires hosts to query this after initialize and before activation.
            // Older processors do not expose it; `None` selects the safe legacy context.
            let process_context_requirements = component
                .cast::<IProcessContextRequirements>()
                .map(|requirements| requirements.getProcessContextRequirements());
            let prefetchable_support = Self::query_prefetchable_support(&component);

            // Establish the component's declared default bus state while it is inactive.
            log::debug!("Step 6: Activating default buses...");
            let bus_activation = Self::initial_load_buses(&component, preparation, bounds)?;
            log::debug!("Default buses activated");

            // Get processor interface
            log::debug!("Step 7: Getting IAudioProcessor interface...");
            let processor = component.cast::<IAudioProcessor>().ok_or_else(|| {
                Error::InterfaceError("Component does not implement IAudioProcessor".to_string())
            })?;
            let sample_size = Self::select_sample_size(&processor)?;
            log::debug!("IAudioProcessor interface obtained");

            // Create component handler for parameter change notifications
            log::debug!("Step 8: Creating component handler...");
            let parameter_changes = Arc::new(Mutex::new(Vec::with_capacity(MAX_EDITOR_FEEDBACK)));
            let component_handler =
                ComWrapper::new(ComponentHandler::new(parameter_changes.clone()));
            log::debug!("Component handler created");

            // Get or create controller (handles both single-component and separate controller)
            log::debug!("Step 9: Getting or creating controller...");
            // A component that directly implements IEditController is a single-component
            // plugin; this distinction matters for state restore (see `single_component`).
            let single_component = component.cast::<IEditController>().is_some();
            let controller = Self::get_or_create_controller(&component, &factory, context)?;
            initialized.attach_controller(controller.clone(), single_component);
            log::debug!(
                "Controller obtained: {} (single_component: {single_component})",
                controller.is_some()
            );

            // Connect component and controller if they are separate
            if let Some(ref ctrl) = controller {
                log::debug!("Step 10: Connecting component and controller...");
                let connection = Self::connect_component_and_controller(&component, ctrl)?;
                initialized.attach_connection(connection);
                log::debug!("Component and controller connected");

                // Set component handler on controller for parameter change notifications
                log::debug!("Step 11: Setting component handler on controller...");
                if let Some(handler_ptr) = component_handler.as_com_ref::<IComponentHandler>() {
                    let result = ctrl.setComponentHandler(handler_ptr.as_ptr());
                    if result == kResultOk {
                        log::debug!("Component handler set on controller successfully");
                    } else {
                        log::warn!(
                            "Failed to set component handler on controller: {:#x}",
                            result
                        );
                    }
                } else {
                    log::error!("Failed to get IComponentHandler COM pointer");
                }

                if !single_component {
                    // A separate controller does not share the component's state implicitly. The
                    // initial synchronization belongs here: both objects are initialized and
                    // connected, while the component is still inactive.
                    let component_state =
                        create_memory_stream_with_metadata(None, StreamStateType::Project);
                    host_app.register_memory_stream(&component_state)?;
                    let component_state_ptr =
                        component_state.to_com_ptr::<IBStream>().ok_or_else(|| {
                            Error::InterfaceError(
                                "failed to create initial component-state stream".to_string(),
                            )
                        })?;
                    let get_state_result = component.getState(component_state_ptr.as_ptr());
                    if get_state_result == kResultOk || get_state_result == kResultTrue {
                        let controller_state = create_memory_stream_from_with_metadata(
                            component_state.to_vec(),
                            None,
                            StreamStateType::Project,
                        );
                        host_app.register_memory_stream(&controller_state)?;
                        let controller_state_ptr =
                            controller_state.to_com_ptr::<IBStream>().ok_or_else(|| {
                                Error::InterfaceError(
                                    "failed to create initial controller-state stream".to_string(),
                                )
                            })?;
                        let set_state_result =
                            ctrl.setComponentState(controller_state_ptr.as_ptr());
                        if set_state_result != kResultOk
                            && set_state_result != kResultTrue
                            && set_state_result != kNotImplemented
                            && set_state_result != kResultFalse
                        {
                            return Err(Error::PluginLoadFailed(format!(
                                "initial controller state synchronization failed: \
                                 {set_state_result:#x}"
                            )));
                        }
                    } else if get_state_result != kNotImplemented
                        && get_state_result != kResultFalse
                    {
                        return Err(Error::PluginLoadFailed(format!(
                            "initial component state read failed: {get_state_result:#x}"
                        )));
                    }
                }
            }

            // Editor resize plumbing (an IPlugFrame the view can call into),
            // plus the Linux IRunLoop registry VSTGUI-based editors need.
            let editor_resize = Arc::new(Mutex::new(None));
            #[cfg(target_os = "linux")]
            let run_loop = Arc::new(Mutex::new(RunLoopRegistry::new()));
            #[cfg(target_os = "linux")]
            let plug_frame = create_host_plug_frame(editor_resize.clone(), run_loop.clone());
            #[cfg(not(target_os = "linux"))]
            let plug_frame = create_host_plug_frame(editor_resize.clone());

            // Create event lists
            log::debug!("Step 13: Creating event lists...");
            let input_events = create_event_list();
            let output_events = create_event_list();
            log::debug!("Event lists created");

            // Extract plugin info from the factory and component. Keyed on the class that was
            // actually instantiated, so a multi-class factory reports the uid the host can
            // reload (or respawn under isolation) to get this same component back.
            let mut updated_info =
                Self::extract_plugin_info(path, &factory, &component, class_index)?;
            // A deferred processor load owns no editor. Creating a probe view
            // can install UI callbacks on the live processor before state is restored.
            updated_info.has_gui = preparation == crate::host::PluginLoadPreparation::Eager
                && probe_editor_view(&controller);

            host_app.configure_data_exchange(
                processor.as_ptr(),
                controller
                    .as_ref()
                    .and_then(|controller| controller.cast::<IDataExchangeReceiver>()),
            );

            log::info!(
                "Plugin info: {} by {}",
                updated_info.name,
                updated_info.vendor
            );

            // The module retains its own factory reference. Retire this local
            // before transferring the module into an owner whose final setup
            // can still fail and destroy it inside this stack frame.
            drop(factory);
            let mut plugin = Self {
                component,
                processor,
                controller,
                single_component,
                info: updated_info,
                compatibility,
                is_active: false,
                is_processing: false,
                sample_rate: processing.map_or(44100.0, |config| config.sample_rate),
                block_size: processing.map_or(512, |config| config.block_size),
                applied_setup: None,
                tempo: processing.map_or(120.0, |config| config.tempo),
                time_sig_numerator: processing.map_or(4, |config| config.time_sig_numerator),
                time_sig_denominator: processing.map_or(4, |config| config.time_sig_denominator),
                playing: true,
                process_mode: initial_process_mode,
                process_context_requirements,
                prefetchable_support,
                sample_size,
                bus_activation,
                next_note_id: 1,
                active_notes: Vec::with_capacity(MAX_TRACKED_NOTES),
                ordinary_note_counts: [0; MIDI_CHANNEL_COUNT * 128],
                midi_mapping_cache: MidiMappingCache::default(),
                dirty_caches: DirtyCaches::default(),
                unit_cache: Mutex::new(None),
                process_data: None,
                processing_resource_bounds: bounds,
                load_preparation: preparation,
                component_handler: Some(component_handler),
                pending_param_changes: Vec::with_capacity(
                    bounds
                        .and_then(|value| value.automation)
                        .map_or(MAX_PENDING_PARAM_CHANGES, |automation| automation.events),
                ),
                gui_param_changes_for_host: Arc::new(Mutex::new(Vec::with_capacity(
                    MAX_EDITOR_FEEDBACK,
                ))),
                output_param_feedback: Arc::new(ArrayQueue::new(MAX_OUTPUT_PARAMETER_FEEDBACK)),
                deferred_controller_sync: ArrayQueue::new(
                    bounds
                        .and_then(|value| value.automation)
                        .map_or(MAX_DEFERRED_CONTROLLER_SYNC, |automation| {
                            automation.events.max(MAX_DEFERRED_CONTROLLER_SYNC)
                        }),
                ),
                input_events,
                output_events,
                chunk_events: Vec::with_capacity(MAX_QUEUED_EVENTS),
                output_events_owned: Arc::new(ArrayQueue::new(MAX_OUTPUT_MIDI)),
                native_editor_owner,
                plugin_view: EditorAttachment::Empty,
                editor_scale_factor: 1.0,
                plug_frame,
                editor_resize,
                #[cfg(target_os = "linux")]
                run_loop,
                // All host storage has been allocated. Consume the guard while
                // the module is still local: no temporary native reference may
                // outlive a failed final setup of the assembled owner.
                connection: initialized.take_connection(),
                _module: module,
                _host_app: host_app,
                control_thread: thread::current().id(),
            };
            // The consumed guard has transferred teardown to this owner.

            // IMidiMapping and unit/program metadata are controller calls and therefore belong
            // here on the loading thread, never in process() or a playback command drain.
            plugin.refresh_midi_mapping_cache();
            plugin.refresh_program_change_cache();

            // Give the processor its own currently-advertised arrangements before the first
            // setup. A refusal is legitimate (the plugin keeps its layout); other failures are
            // surfaced instead of being silently discarded.
            plugin.finish_load_preparation()?;

            log::info!("=== PLUGIN LOADING COMPLETE ===");
            log::info!(
                "Has GUI: {}, Active: {}",
                plugin.info.has_gui,
                plugin.is_active
            );
            Ok(plugin)
        }
    }

    /// Put the component into the active state (`IComponent::setActive(true)`).
    ///
    /// Only valid once the component has been given a `ProcessSetup` — see the ordering note in
    /// [`Self::load`].
    fn activate(&mut self) -> Result<()> {
        let result = self.set_component_active(true);
        if result != kResultOk {
            return Err(Error::Other(format!(
                "Failed to activate component: {result:#x}"
            )));
        }
        self.is_active = true;
        Ok(())
    }

    fn checked_event_readiness(&self) -> std::result::Result<(), NativeEventError> {
        self.visit_native_event_bus_constraints(&mut |_, _, _, _, _, _| Ok(()))
            .map_err(|error| match error {
                Error::NativeEvent(error) => error,
                _ => NativeEventError::PreparationRequired,
            })
    }

    fn set_component_active(&mut self, active: bool) -> tresult {
        self.bus_activation.event_readiness = None;
        set_native_component_active(&self.component, &self._host_app, active)
    }

    fn deactivate_for_configuration(&mut self) -> Result<()> {
        let result = self.set_component_active(false);
        if result != kResultOk {
            return Err(Error::NativeEvent(NativeEventError::ComponentActivation {
                active: false,
                result,
            }));
        }
        self.is_active = false;
        Ok(())
    }

    /// Describe the plugin class at `class_index` — the class [`Self::create_component`]
    /// actually instantiated, not merely the first audio class the factory lists. A factory can
    /// export several audio classes (a synth plus its effect sibling, or per-format variants),
    /// and the reported `uid` is what a host stores to reload this exact plugin.
    fn extract_plugin_info(
        path: &std::path::Path,
        factory: &ComPtr<IPluginFactory>,
        component: &ComPtr<IComponent>,
        class_index: i32,
    ) -> Result<PluginInfo> {
        unsafe {
            // Get factory info
            let mut factory_info: PFactoryInfo = std::mem::zeroed();
            factory.getFactoryInfo(&mut factory_info);
            let mut vendor = crate::internal::utils::c_str_to_string(&factory_info.vendor);

            let mut class_info: PClassInfo = std::mem::zeroed();
            if factory.getClassInfo(class_index, &mut class_info) != kResultOk {
                return Err(Error::PluginLoadFailed(format!(
                    "Could not read class info for the instantiated class (index {class_index})"
                )));
            }

            let mut name = crate::internal::utils::c_str_to_string(&class_info.name);
            let uid = crate::internal::utils::format_class_uid(&class_info.cid);

            // Count audio buses
            let audio_inputs =
                component.getBusCount(sdk_enum_i32(kAudio), sdk_enum_i32(kInput)) as u32;
            let audio_outputs =
                component.getBusCount(sdk_enum_i32(kAudio), sdk_enum_i32(kOutput)) as u32;

            // Real version + sub-categories via IPluginFactory2 when the factory
            // provides it; left empty (honest) rather than faked when it doesn't.
            let (mut version, mut category) = factory
                .cast::<IPluginFactory2>()
                .and_then(|f2| {
                    let mut info2: PClassInfo2 = std::mem::zeroed();
                    if f2.getClassInfo2(class_index, &mut info2) == kResultOk {
                        Some((
                            crate::internal::utils::c_str_to_string(&info2.version),
                            crate::internal::utils::c_str_to_string(&info2.subCategories),
                        ))
                    } else {
                        None
                    }
                })
                .unwrap_or_default();

            // Factory3 carries class/vendor/version names as UTF-16. Prefer it so non-ASCII
            // metadata is not mangled, while retaining Factory2/legacy fallbacks.
            if let Some(factory3) = factory.cast::<IPluginFactory3>() {
                let mut info3: PClassInfoW = std::mem::zeroed();
                if factory3.getClassInfoUnicode(class_index, &mut info3) == kResultOk {
                    let utf16 = |value: &[u16]| {
                        let end = value.iter().position(|&ch| ch == 0).unwrap_or(value.len());
                        String::from_utf16_lossy(&value[..end])
                    };
                    let unicode_name = utf16(&info3.name);
                    let unicode_vendor = utf16(&info3.vendor);
                    let unicode_version = utf16(&info3.version);
                    if !unicode_name.is_empty() {
                        name = unicode_name;
                    }
                    if !unicode_vendor.is_empty() {
                        vendor = unicode_vendor;
                    }
                    if !unicode_version.is_empty() {
                        version = unicode_version;
                    }
                    let unicode_category =
                        crate::internal::utils::c_str_to_string(&info3.subCategories);
                    if !unicode_category.is_empty() {
                        category = unicode_category;
                    }
                }
            }

            // MIDI capability from the presence of event buses, not a guess.
            let has_midi_input =
                component.getBusCount(sdk_enum_i32(kEvent), sdk_enum_i32(kInput)) > 0;
            let has_midi_output =
                component.getBusCount(sdk_enum_i32(kEvent), sdk_enum_i32(kOutput)) > 0;

            Ok(PluginInfo {
                path: path.to_path_buf(),
                name,
                vendor,
                version,
                category,
                uid,
                audio_inputs,
                audio_outputs,
                has_gui: false, // Will be updated by caller
                has_midi_input,
                has_midi_output,
            })
        }
    }

    /// Find and create the audio component from the factory, returning it together with the
    /// factory class index it came from (so the reported [`PluginInfo`] describes that class).
    unsafe fn create_component(
        factory: &ComPtr<IPluginFactory>,
        target_class_id: Option<&str>,
    ) -> Result<(ComPtr<IComponent>, i32)> {
        let num_classes = factory.countClasses();

        for i in 0..num_classes {
            let mut class_info = std::mem::zeroed();
            if factory.getClassInfo(i, &mut class_info) == kResultOk {
                let category = crate::internal::utils::c_str_to_string(&class_info.category);

                let class_id = crate::internal::utils::format_class_uid(&class_info.cid);
                let is_target = target_class_id.is_none_or(|target| {
                    crate::internal::utils::class_uid_matches(&class_id, target)
                });

                if category.contains("Audio Module Class") && is_target {
                    let mut component_ptr: *mut IComponent = ptr::null_mut();

                    let result = factory.createInstance(
                        class_info.cid.as_ptr() as *const std::os::raw::c_char,
                        IComponent::IID.as_ptr() as *const std::os::raw::c_char,
                        &mut component_ptr as *mut _ as *mut _,
                    );

                    if result == kResultOk && !component_ptr.is_null() {
                        let component = ComPtr::from_raw(component_ptr).ok_or_else(|| {
                            Error::PluginLoadFailed("Failed to create component".to_string())
                        })?;
                        return Ok((component, i));
                    }
                }
            }
        }

        Err(Error::PluginLoadFailed(match target_class_id {
            Some(class_id) => format!("Audio component class {class_id} was not found in plugin"),
            None => "No audio component found in plugin".to_string(),
        }))
    }

    /// Map the configured [`ProcessMode`](crate::plugin::ProcessMode) to the VST3 enum value.
    fn vst_process_mode(&self) -> i32 {
        match self.process_mode {
            crate::plugin::ProcessMode::Offline => sdk_enum_i32(ProcessModes_::kOffline),
            crate::plugin::ProcessMode::Prefetch => sdk_enum_i32(ProcessModes_::kPrefetch),
            crate::plugin::ProcessMode::Realtime => sdk_enum_i32(ProcessModes_::kRealtime),
        }
    }

    #[allow(clippy::unnecessary_cast)]
    fn validate_process_mode(&self, mode: crate::plugin::ProcessMode) -> Result<()> {
        if mode == crate::plugin::ProcessMode::Prefetch {
            match self.prefetchable_support {
                Some(value)
                    if value == ePrefetchableSupport_::kIsNeverPrefetchable as u32
                        || value == ePrefetchableSupport_::kIsNotYetPrefetchable as u32 =>
                {
                    return Err(Error::Other(
                        "plugin currently reports that prefetch processing is unsupported"
                            .to_string(),
                    ));
                }
                // A processor without IPrefetchableSupport predates the policy interface. Keep
                // the legacy behaviour and let setupProcessing accept or reject kPrefetch.
                _ => {}
            }
        }
        Ok(())
    }

    #[allow(clippy::unnecessary_cast)]
    unsafe fn query_prefetchable_support(component: &ComPtr<IComponent>) -> Option<u32> {
        let support = component.cast::<IPrefetchableSupport>()?;
        let mut value = ePrefetchableSupport_::kIsNotYetPrefetchable as u32;
        let result = support.getPrefetchableSupport(&mut value);
        (result == kResultOk || result == kResultTrue).then_some(value)
    }

    unsafe fn select_sample_size(
        processor: &ComPtr<IAudioProcessor>,
    ) -> Result<ProcessingSampleSize> {
        let sample32 = sdk_enum_i32(SymbolicSampleSizes_::kSample32);
        if processor.canProcessSampleSize(sample32) == kResultOk {
            return Ok(ProcessingSampleSize::F32);
        }
        let sample64 = sdk_enum_i32(SymbolicSampleSizes_::kSample64);
        if processor.canProcessSampleSize(sample64) == kResultOk {
            return Ok(ProcessingSampleSize::F64);
        }
        Err(Error::InterfaceError(
            "plugin supports neither 32-bit nor 64-bit processing".to_string(),
        ))
    }

    unsafe fn negotiate_default_bus_arrangements(&self) -> Result<()> {
        let arrangements = self.bus_arrangements()?;
        let raw = |rows: &[crate::audio::SpeakerArrangement]| -> Result<Vec<u64>> {
            if self.processing_resource_bounds.is_some() {
                let mut result = crate::audio::processing_resources::vector(rows.len())?;
                for row in rows {
                    result.push(row.raw());
                }
                Ok(result)
            } else {
                Ok(rows.iter().map(|row| row.raw()).collect())
            }
        };
        let mut inputs = raw(&arrangements.inputs)?;
        let mut outputs = raw(&arrangements.outputs)?;
        let result = self.processor.setBusArrangements(
            inputs.as_mut_ptr(),
            inputs.len() as i32,
            outputs.as_mut_ptr(),
            outputs.len() as i32,
        );
        if result == kResultOk || result == kResultTrue || result == kResultFalse {
            if result == kResultFalse {
                log::debug!("plugin declined its advertised default bus arrangements");
            }
            Ok(())
        } else {
            Err(Error::InterfaceError(format!(
                "default setBusArrangements failed: {result:#x}"
            )))
        }
    }

    /// The configuration currently baked into the plugin via `setupProcessing`.
    fn current_setup(&self) -> AppliedSetup {
        AppliedSetup {
            sample_rate: self.sample_rate,
            block_size: self.block_size,
            process_mode: self.vst_process_mode(),
            symbolic_sample_size: self.sample_size.symbolic(),
        }
    }

    /// Set up processing with the current configuration. VST3 requires the component to be
    /// **inactive**; every caller either runs before the first activation or deactivates first.
    fn setup_processing(&mut self) -> Result<()> {
        // Existing undelivered parameter input takes precedence over lifecycle
        // refusal. Both checks are pure and must leave its owner/setup untouched.
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        if self.is_active || self.is_processing {
            return Err(Error::Other(
                "processing setup requires an inactive, stopped component".to_string(),
            ));
        }
        // A failed cold preparation must not retain the old start_processing fast path.
        // The old ProcessData may remain owned, but is unusable until a complete retry.
        self.applied_setup = None;
        self.bus_activation.event_readiness = None;
        if let Some(bounds) = self.processing_resource_bounds {
            bounds.frames(self.block_size)?;
        }
        if self.load_preparation == crate::host::PluginLoadPreparation::Eager {
            if let Some(bounds) = self.processing_resource_bounds {
                reconcile_audio_bus_activation_with_bounds(
                    &self.component,
                    &mut self.bus_activation,
                    Some(bounds),
                )?;
            } else {
                reconcile_audio_bus_activation(&self.component, &mut self.bus_activation)?;
            }
        }

        unsafe {
            // Set up processing
            let setup = ProcessSetup {
                processMode: self.vst_process_mode(),
                symbolicSampleSize: self.sample_size.symbolic(),
                maxSamplesPerBlock: self.block_size as i32,
                sampleRate: self.sample_rate,
            };

            let result = self.processor.setupProcessing(&setup as *const _ as *mut _);
            if result != kResultOk {
                return Err(Error::InterfaceError(format!(
                    "Failed to setup processing: {:#x}",
                    result
                )));
            }

            if self.load_preparation == crate::host::PluginLoadPreparation::Deferred {
                if self.process_data.is_none() {
                    let (inputs, outputs) = Self::activate_default_event_buses(&self.component)?;
                    self.bus_activation.event_inputs = inputs;
                    self.bus_activation.event_outputs = outputs;
                    self.refresh_program_change_cache();
                }
                if let Some(bounds) = self.processing_resource_bounds {
                    reconcile_audio_bus_activation_with_bounds(
                        &self.component,
                        &mut self.bus_activation,
                        Some(bounds),
                    )?;
                } else {
                    reconcile_audio_bus_activation(&self.component, &mut self.bus_activation)?;
                }
            }
            // Create process data
            self.create_process_data()?;
            self.applied_setup = Some(self.current_setup());

            Ok(())
        }
    }

    /// Create processing data structures
    // `as u32` on the StatesAndFlags_ constants is required where they are generated as
    // `i32`; on targets where they are already `u32` clippy flags it as redundant.
    #[allow(clippy::unnecessary_cast)]
    fn create_process_data(&mut self) -> Result<()> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        unsafe {
            let mut data = Box::new(HostProcessData {
                process_data: std::mem::zeroed(),
                sample_buffers: match self.sample_size {
                    ProcessingSampleSize::F32 => HostSampleBuffers::F32(TypedSampleBuffers {
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        input_channel_ptrs: SendChannelPtrs(Vec::new()),
                        output_channel_ptrs: SendChannelPtrs(Vec::new()),
                    }),
                    ProcessingSampleSize::F64 => HostSampleBuffers::F64(TypedSampleBuffers {
                        inputs: Vec::new(),
                        outputs: Vec::new(),
                        input_channel_ptrs: SendChannelPtrs(Vec::new()),
                        output_channel_ptrs: SendChannelPtrs(Vec::new()),
                    }),
                },
                input_bus_buffers: Vec::new(),
                output_bus_buffers: Vec::new(),
                process_context: std::mem::zeroed(),
                process_context_requirements: self.process_context_requirements,
                transport_tempo: self.tempo,
                musical_reference: None,
                active_note_events: ComWrapper::new(ActiveNoteEventList::new()),
                input_param_changes: ComWrapper::new(ParameterChanges::default()),
                automation_input: self
                    .processing_resource_bounds
                    .and_then(|bounds| bounds.automation)
                    .map(super::automation_input::AutomationInput::new)
                    .transpose()?,
                output_param_changes: super::automation_output::NativeParameterOutput::new(
                    self.processing_resource_bounds
                        .and_then(|bounds| bounds.automation_output),
                )?,
            });

            // Initialize process context
            data.process_context.sampleRate = self.sample_rate;
            if process_context_needs(
                self.process_context_requirements,
                IProcessContextRequirements_::Flags_::kNeedSystemTime as u32,
            ) && self.process_context_requirements.is_some()
            {
                data.process_context.systemTime = current_system_time_nanos();
            }
            if process_context_needs(
                self.process_context_requirements,
                IProcessContextRequirements_::Flags_::kNeedTempo as u32,
            ) {
                data.process_context.tempo = self.tempo;
            }
            if process_context_needs(
                self.process_context_requirements,
                IProcessContextRequirements_::Flags_::kNeedTimeSignature as u32,
            ) {
                data.process_context.timeSigNumerator = self.time_sig_numerator;
                data.process_context.timeSigDenominator = self.time_sig_denominator;
            }
            data.process_context.state = process_context_state(
                self.process_context_requirements,
                self.playing,
                PROCESS_CONTEXT_STATE
                    | if self.process_context_requirements.is_some()
                        && process_context_needs(
                            self.process_context_requirements,
                            IProcessContextRequirements_::Flags_::kNeedSystemTime as u32,
                        )
                    {
                        ProcessContext_::StatesAndFlags_::kSystemTimeValid as u32
                    } else {
                        0
                    },
            );

            // Set up process data
            data.process_data.processMode = self.vst_process_mode();
            data.process_data.numSamples = self.block_size as i32;
            data.process_data.symbolicSampleSize = self.sample_size.symbolic();
            data.process_data.processContext = &mut data.process_context;

            // Set up event lists
            data.process_data.inputEvents = self
                .input_events
                .as_com_ref::<IEventList>()
                .map(|ptr| ptr.as_ptr())
                .unwrap_or(ptr::null_mut());
            data.process_data.outputEvents = self
                .output_events
                .as_com_ref::<IEventList>()
                .map(|ptr| ptr.as_ptr())
                .unwrap_or(ptr::null_mut());

            // Set up parameter changes
            data.process_data.inputParameterChanges = data
                .input_param_changes
                .as_com_ref::<IParameterChanges>()
                .map(|ptr| ptr.as_ptr())
                .unwrap_or(ptr::null_mut());
            data.process_data.outputParameterChanges = data.output_param_changes.as_ptr();

            // Prepare buffers
            self.prepare_buffers(&mut data)?;

            self.process_data = Some(data);
            Ok(())
        }
    }

    /// Prepare audio buffers based on plugin bus configuration
    unsafe fn prepare_buffers(&mut self, data: &mut HostProcessData) -> Result<()> {
        let input_bus_count = self
            .component
            .getBusCount(sdk_enum_i32(kAudio), sdk_enum_i32(kInput));
        let output_bus_count = self
            .component
            .getBusCount(sdk_enum_i32(kAudio), sdk_enum_i32(kOutput));
        data.input_bus_buffers.clear();
        data.output_bus_buffers.clear();
        if let Some(bounds) = self.processing_resource_bounds {
            let inputs = bounds.native_buses(input_bus_count)?;
            let outputs = bounds.native_buses(output_bus_count)?;
            data.input_bus_buffers = crate::audio::processing_resources::vector(inputs)?;
            data.output_bus_buffers = crate::audio::processing_resources::vector(outputs)?;
        }
        let mut declared = 0;

        let channel_count = |direction: i32, bus_idx: i32| {
            let mut bus_info: BusInfo = std::mem::zeroed();
            if self
                .component
                .getBusInfo(sdk_enum_i32(kAudio), direction, bus_idx, &mut bus_info)
                == kResultOk
            {
                return bus_info.channelCount.max(0);
            }
            // A failed getBusInfo must not remove the slot and shift every later bus index.
            // Fall back to the processor's arrangement, whose set bits define its channels.
            let mut arrangement = 0u64;
            if self
                .processor
                .getBusArrangement(direction, bus_idx, &mut arrangement)
                == kResultOk
            {
                arrangement.count_ones() as i32
            } else {
                0
            }
        };

        for bus_idx in 0..input_bus_count {
            let mut bus: AudioBusBuffers = std::mem::zeroed();
            bus.numChannels = channel_count(sdk_enum_i32(kInput), bus_idx);
            if let Some(bounds) = self.processing_resource_bounds {
                let count = bus.numChannels.max(0) as usize;
                bounds.channels(count)?;
                declared = crate::audio::processing_resources::add(declared, count)?;
                bounds.total(declared)?;
            }
            data.input_bus_buffers.push(bus);
        }
        for bus_idx in 0..output_bus_count {
            let mut bus: AudioBusBuffers = std::mem::zeroed();
            bus.numChannels = channel_count(sdk_enum_i32(kOutput), bus_idx);
            if let Some(bounds) = self.processing_resource_bounds {
                let count = bus.numChannels.max(0) as usize;
                bounds.channels(count)?;
                declared = crate::audio::processing_resources::add(declared, count)?;
                bounds.total(declared)?;
            }
            data.output_bus_buffers.push(bus);
        }

        match &mut data.sample_buffers {
            HostSampleBuffers::F32(samples) => {
                *samples = if let Some(bounds) = self.processing_resource_bounds {
                    build_typed_sample_buffers_bounded(
                        bounds,
                        self.block_size,
                        &data.input_bus_buffers,
                        &self.bus_activation.audio_inputs,
                        &data.output_bus_buffers,
                        &self.bus_activation.audio_outputs,
                    )?
                } else {
                    build_typed_sample_buffers(
                        self.block_size,
                        &data.input_bus_buffers,
                        &self.bus_activation.audio_inputs,
                        &data.output_bus_buffers,
                        &self.bus_activation.audio_outputs,
                    )
                };
            }
            HostSampleBuffers::F64(samples) => {
                *samples = if let Some(bounds) = self.processing_resource_bounds {
                    build_typed_sample_buffers_bounded(
                        bounds,
                        self.block_size,
                        &data.input_bus_buffers,
                        &self.bus_activation.audio_inputs,
                        &data.output_bus_buffers,
                        &self.bus_activation.audio_outputs,
                    )?
                } else {
                    build_typed_sample_buffers(
                        self.block_size,
                        &data.input_bus_buffers,
                        &self.bus_activation.audio_inputs,
                        &data.output_bus_buffers,
                        &self.bus_activation.audio_outputs,
                    )
                };
            }
        }
        data.bind_audio_io();

        log::debug!(
            "Prepared buffers: {} input buses, {} output buses, {} input channels, {} output channels",
            input_bus_count,
            output_bus_count,
            data.sample_buffers.input_channel_count(),
            data.sample_buffers.output_channel_count()
        );

        Ok(())
    }
}

impl PluginImpl {
    fn capture_native_state_bounded(
        &mut self,
        state_limit: usize,
        buffer_grant: usize,
    ) -> std::result::Result<
        crate::configuration_capture::BoundedConfigurationState,
        crate::configuration_capture::ConfigurationCaptureError,
    > {
        use super::bounded_configuration_stream::ConfigurationCaptureStream;
        use crate::configuration_capture::{
            BoundedConfigurationState, ConfigurationCaptureBuffers,
            ConfigurationCaptureError as CaptureError, ConfigurationStatePart,
        };
        if thread::current().id() != self.control_thread {
            return Err(CaptureError::WrongThread);
        }
        if self
            .pending_processor_parameter_input()
            .map_err(|_| CaptureError::PoisonedBuffer)?
        {
            return Err(CaptureError::PendingParameterDelivery);
        }
        if !self.deferred_controller_sync.is_empty() {
            return Err(CaptureError::PendingControllerSynchronization);
        }
        let header = crate::plugin::STATE_SNAPSHOT_HEADER_SIZE;
        if !(header..=crate::plugin::MAX_STATE_SNAPSHOT_BYTES).contains(&state_limit) {
            return Err(CaptureError::InvalidLimit { limit: state_limit });
        }
        let payload_limit = state_limit - header;
        let separate_controller = self.controller.is_some() && !self.single_component;
        let stream_count = if separate_controller { 2 } else { 1 };
        let required = payload_limit
            .checked_mul(stream_count)
            .and_then(|bytes| bytes.checked_add(state_limit))
            .ok_or(CaptureError::ExtentOverflow)?;
        if required > buffer_grant {
            return Err(CaptureError::BufferGrantExceeded {
                required,
                granted: buffer_grant,
            });
        }
        // Reserve every capture/envelope buffer before calling native state code.
        let component_stream = ComWrapper::new(ConfigurationCaptureStream::new(payload_limit)?);
        let controller_stream = if separate_controller {
            Some(ComWrapper::new(ConfigurationCaptureStream::new(
                payload_limit,
            )?))
        } else {
            None
        };
        let mut output = Vec::new();
        output
            .try_reserve_exact(state_limit)
            .map_err(|_| CaptureError::AllocationFailed)?;
        let stream_payload_bytes = component_stream
            .payload_allocation_bytes()?
            .checked_add(match &controller_stream {
                Some(stream) => stream.payload_allocation_bytes()?,
                None => 0,
            })
            .ok_or(CaptureError::ExtentOverflow)?;
        let buffers = ConfigurationCaptureBuffers {
            stream_payload_bytes,
            envelope_capacity_bytes: output.capacity(),
        };
        let actual_peak = buffers
            .peak_buffer_bytes()
            .ok_or(CaptureError::ExtentOverflow)?;
        if actual_peak > buffer_grant {
            return Err(CaptureError::BufferGrantExceeded {
                required: actual_peak,
                granted: buffer_grant,
            });
        }
        self._host_app.register_capture_stream(&component_stream)?;
        if let Some(stream) = controller_stream.as_ref() {
            self._host_app.register_capture_stream(stream)?;
        }
        let component_ptr = component_stream
            .to_com_ptr::<IBStream>()
            .ok_or(CaptureError::StreamInterfaceUnavailable)?;
        let component_result = unsafe { self.component.getState(component_ptr.as_ptr()) };
        let component_len = component_stream.seal()?;
        if component_result == kNotImplemented || component_result == kResultFalse {
            return Err(CaptureError::Unavailable);
        }
        if component_result != kResultOk {
            return Err(CaptureError::NativeFailure {
                part: ConfigurationStatePart::Component,
                result: component_result,
            });
        }
        let mut controller_len = None;
        if let (Some(controller), Some(stream)) = (&self.controller, &controller_stream) {
            stream.set_write_limit(payload_limit - component_len)?;
            let stream_ptr = stream
                .to_com_ptr::<IBStream>()
                .ok_or(CaptureError::StreamInterfaceUnavailable)?;
            let result = unsafe { controller.getState(stream_ptr.as_ptr()) };
            let captured_len = stream.seal()?;
            if result == kResultOk {
                controller_len = Some(captured_len);
            } else if result != kNotImplemented && result != kResultFalse {
                return Err(CaptureError::NativeFailure {
                    part: ConfigurationStatePart::Controller,
                    result,
                });
            }
        }
        if !self.deferred_controller_sync.is_empty() {
            return Err(CaptureError::PendingControllerSynchronization);
        }
        crate::plugin::encode_configuration_capture_into(
            &mut output,
            &component_stream,
            component_len,
            controller_stream
                .as_ref()
                .zip(controller_len)
                .map(|(stream, len)| (&**stream, len)),
        )?;
        Ok(BoundedConfigurationState {
            bytes: output,
            buffers,
        })
    }

    fn current_audio_bus_layout(&self) -> Result<AudioBusLayout> {
        process_audio_bus_layout(&self.process_data, &self.bus_activation)
    }
}

impl PluginInternal for PluginImpl {
    fn processing_resource_bounds(&self) -> Option<crate::audio::ProcessingResourceBounds> {
        self.processing_resource_bounds
    }
    fn prepared_meter_channels(&self) -> Option<Option<usize>> {
        if self.processing_resource_bounds.is_none()
            && self.load_preparation == crate::host::PluginLoadPreparation::Eager
        {
            return None;
        }
        Some(if self.applied_setup == Some(self.current_setup()) {
            self.process_data
                .as_ref()
                .map(|data| data.sample_buffers.output_channel_count())
        } else {
            None
        })
    }
    fn visit_retained_host_created_storage(
        &mut self,
        visitor: &mut dyn crate::host_storage::HostStorageVisitor,
    ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
        if thread::current().id() != self.control_thread {
            return Err(crate::host_storage::HostStorageError::WrongThread);
        }
        use crate::host_storage::HostStorageRef;
        visitor.visit(HostStorageRef::path(&self.info.path)?)?;
        for text in [
            &self.info.name,
            &self.info.vendor,
            &self.info.version,
            &self.info.category,
            &self.info.uid,
        ] {
            visitor.visit(HostStorageRef::string(text)?)?;
        }
        visitor.visit(HostStorageRef::vector(&self.compatibility)?)?;
        for entry in &self.compatibility {
            visitor.visit(HostStorageRef::string(&entry.new_class_id)?)?;
            visitor.visit(HostStorageRef::vector(&entry.old_class_ids)?)?;
            for class in &entry.old_class_ids {
                visitor.visit(HostStorageRef::string(class)?)?;
            }
        }
        visitor.visit(HostStorageRef::vector(&self.bus_activation.audio_inputs)?)?;
        visitor.visit(HostStorageRef::vector(&self.bus_activation.audio_outputs)?)?;
        visitor.visit(HostStorageRef::vector(&self.bus_activation.event_inputs)?)?;
        visitor.visit(HostStorageRef::vector(&self.bus_activation.event_outputs)?)?;
        visitor.visit(HostStorageRef::vector(&self.active_notes)?)?;
        visitor.visit(HostStorageRef::vector(
            &self.midi_mapping_cache.assignments,
        )?)?;
        visitor.visit(HostStorageRef::vector(&self.pending_param_changes)?)?;
        let units = self
            .unit_cache
            .lock()
            .map_err(|_| crate::host_storage::HostStorageError::PoisonedOwner)?;
        if let Some(units) = units.as_ref() {
            visitor.visit(HostStorageRef::vector(units)?)?;
            for unit in units {
                visitor.visit(HostStorageRef::string(&unit.name)?)?;
                visitor.visit(HostStorageRef::vector(&unit.programs)?)?;
                for name in &unit.programs {
                    visitor.visit(HostStorageRef::string(name)?)?;
                }
            }
        }
        drop(units);
        if let Some(process) = &self.process_data {
            visitor.visit(HostStorageRef::boxed(process))?;
            process.visit_owned_storage(visitor)?;
        }
        if let Some(connection) = &self.connection {
            connection.visit_owned_storage(visitor)?;
        }
        visitor.visit(HostStorageRef::com(&self.input_events))?;
        self.input_events.visit_owned_storage(visitor)?;
        visitor.visit(HostStorageRef::com(&self.output_events))?;
        self.output_events.visit_owned_storage(visitor)?;
        visitor.visit(HostStorageRef::arc(&self.gui_param_changes_for_host))?;
        {
            let changes = self
                .gui_param_changes_for_host
                .lock()
                .map_err(|_| crate::host_storage::HostStorageError::PoisonedOwner)?;
            visitor.visit(HostStorageRef::vector(&changes)?)?;
        }
        visitor.visit(HostStorageRef::arc(&self.output_param_feedback))?;
        visitor.visit(HostStorageRef::queue(self.output_param_feedback.as_ref()))?;
        visitor.visit(HostStorageRef::queue(&self.deferred_controller_sync))?;
        visitor.visit(HostStorageRef::vector(&self.chunk_events)?)?;
        for event in self.chunk_events.iter().flatten() {
            super::com_implementations::visit_event_payload(event, visitor)?;
        }
        visitor.visit(HostStorageRef::com(&self.plug_frame))?;
        self.plug_frame.visit_owned_storage(visitor)?;
        visitor.visit(HostStorageRef::arc(&self.editor_resize))?;
        visitor.visit(HostStorageRef::arc(&self.output_events_owned))?;
        // The product's retained child has no external output consumer aliases.
        // A library user may create such handles; in that case a complete
        // payload borrow requires an explicit consumer/producer handoff and is
        // refused here instead of inspecting concurrent slots or charging zero.
        let output = Arc::get_mut(&mut self.output_events_owned)
            .ok_or(crate::host_storage::HostStorageError::NonExclusiveSharedOwner)?;
        visitor.visit(HostStorageRef::queue(output))?;
        output.try_for_each_occupied(|event| {
            super::com_implementations::visit_event_payload(event, visitor)
        })?;
        if let Some(handler) = &self.component_handler {
            visitor.visit(HostStorageRef::com(handler))?;
            handler.visit_owned_storage(visitor)?;
        }
        visitor.visit(HostStorageRef::boxed(&self._module))?;
        self._module.visit_owned_storage(visitor)?;
        visitor.visit(HostStorageRef::com(&self._host_app))?;
        self._host_app.visit_progress_storage(visitor)?;
        self._host_app.visit_data_exchange_storage(visitor)?;
        self._host_app.visit_retained_com_storage(visitor)
    }
    fn native_editor_attachment_owner(&self) -> Option<crate::plugin::NativeEditorAttachmentOwner> {
        Some(self.native_editor_owner)
    }

    fn borrow_editor_control(&mut self) -> Result<crate::plugin::PluginEditorControl<'_>> {
        self.ensure_control_thread("borrow native editor control")?;
        Ok(crate::plugin::PluginEditorControl::from_role(Box::new(
            self.editor_fields(),
        )))
    }

    fn can_split_editor_processing(&self) -> bool {
        self.is_active && self.is_processing && self.process_data.is_some()
    }

    fn split_editor_processing(
        &mut self,
    ) -> Result<crate::plugin::PluginEditorProcessingSplit<'_>> {
        self.ensure_control_thread("split editor and processing roles")?;
        if !self.can_split_editor_processing() {
            return Err(Error::NotProcessing);
        }
        let editor = PluginEditorFields {
            controller: &self.controller,
            component_handler: &self.component_handler,
            event_inputs: &self.bus_activation.event_inputs,
            native_editor_owner: self.native_editor_owner,
            plugin_view: &mut self.plugin_view,
            editor_scale_factor: &mut self.editor_scale_factor,
            plug_frame: &self.plug_frame,
            editor_resize: &self.editor_resize,
            deferred_controller_sync: &self.deferred_controller_sync,
            output_param_feedback: &self.output_param_feedback,
            host_app: &self._host_app,
            control_thread: self.control_thread,
            #[cfg(target_os = "linux")]
            run_loop: &self.run_loop,
            #[cfg(target_os = "linux")]
            factory_run_loop: self._module.factory_run_loop(),
        };
        let processor = PluginProcessFields {
            processor: &self.processor,
            midi_mapping: &self.midi_mapping_cache,
            is_active: self.is_active,
            is_processing: self.is_processing,
            sample_rate: self.sample_rate,
            block_size: self.block_size,
            process_data: &mut self.process_data,
            bus_activation: &self.bus_activation,
            component_handler: &self.component_handler,
            pending_param_changes: &mut self.pending_param_changes,
            input_events: &self.input_events,
            output_events: &self.output_events,
            chunk_events: &mut self.chunk_events,
            gui_param_changes_for_host: &self.gui_param_changes_for_host,
            output_param_feedback: &self.output_param_feedback,
            output_events_owned: &self.output_events_owned,
            deferred_controller_sync: &self.deferred_controller_sync,
            host_app: &self._host_app,
        };
        Ok(crate::plugin::PluginEditorProcessingSplit::from_roles(
            Box::new(editor),
            Box::new(processor),
        ))
    }

    fn set_process_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
    ) -> Result<()> {
        self.process_fields().set_signal_timeline_context(context)
    }

    fn set_process_musical_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
        reference: crate::audio::ProcessMusicalReference,
    ) -> Result<()> {
        self.process_fields()
            .install_musical_timeline_context(context, reference)
    }

    fn set_process_cycle(&mut self, music: Option<[f64; 2]>) -> Result<()> {
        self.process_fields().install_process_cycle(music)
    }

    fn set_parameter(&mut self, id: u32, value: f64) -> Result<()> {
        self.set_parameter_at(id, value, 0)
    }

    fn set_parameter_at(&mut self, id: u32, value: f64, sample_offset: i32) -> Result<()> {
        if self.controller.is_none() {
            return Err(Error::InterfaceError("No controller available".to_string()));
        }
        // VST3 requires both halves: the controller (for GUI/display/formatting) and the
        // processor's input queue (so the change reaches the audio DSP) at `sample_offset` in
        // the next process() block. `queue_processor_parameter_at` owns both.
        self.queue_processor_parameter_at(id, value, sample_offset)
    }

    fn queue_processor_parameter_at(
        &mut self,
        id: u32,
        value: f64,
        sample_offset: i32,
    ) -> Result<()> {
        // Every route into the processor queue also updates the controller, so a value set
        // through `AudioHandle`/`RtControl` (or a mapped MIDI controller) is reflected by the
        // plugin's own editor, `get_parameter`, `format_parameter` and saved state — deferred
        // to the control thread when it arrives from the audio callback.
        let change = admit_parameter_change(
            self.pending_param_changes.len(),
            self.pending_param_changes.capacity(),
            id,
            value,
            sample_offset,
        )?;
        // Reserve both existing inputs before any native setter. Main-thread
        // values enter the same FIFO, so reentrant suffixes cannot overwrite
        // a newer direct edit with an older mirror after this call returns.
        self.deferred_controller_sync
            .push((id, value))
            .map_err(|_| Error::NativeParameter(NativeParameterError::ControllerCapacity))?;
        self.pending_param_changes.push(change);
        self.drain_deferred_controller_sync();
        Ok(())
    }

    fn set_tempo(&mut self, bpm: f64) -> Result<()> {
        if self
            .process_data
            .as_ref()
            .is_some_and(|data| data.musical_reference.is_some())
        {
            return Err(Error::MusicalTime(MusicalTimeError::AnchoredTempo));
        }
        self.update_tempo(bpm);
        Ok(())
    }

    fn set_time_signature(&mut self, numerator: i32, denominator: i32) -> Result<()> {
        if self
            .process_data
            .as_ref()
            .and_then(|data| data.musical_reference)
            .and_then(|reference| reference.time_signature())
            .is_some()
        {
            return Err(Error::MusicalTime(MusicalTimeError::AnchoredTimeSignature));
        }
        self.update_time_signature(numerator, denominator);
        Ok(())
    }

    fn set_playing(&mut self, playing: bool) -> Result<()> {
        self.update_playing(playing);
        Ok(())
    }

    fn get_parameter(&self, id: u32) -> Result<f64> {
        self.ensure_control_thread("controller parameter query")?;
        self.drain_deferred_controller_sync();
        self.ensure_controller_parameters_ready()?;
        if let Some(ref controller) = self.controller {
            let value = unsafe { controller.getParamNormalized(id) };
            self.ensure_controller_parameters_ready()?;
            Ok(value)
        } else {
            Err(Error::InterfaceError("No controller available".to_string()))
        }
    }

    fn visit_controller_parameters_bounded(
        &self,
        maximum: usize,
        frame: &mut crate::controller_parameters::ControllerParameterQueryFrame,
        visitor: &mut dyn FnMut(
            usize,
            crate::controller_parameters::ControllerParameterRef<'_>,
        ) -> Result<()>,
    ) -> Result<usize> {
        self.ensure_control_thread("bounded controller observation")?;
        // An observation, never a disguised controller synchronization setter.
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::Other(
                "deferred controller synchronization is pending".to_owned(),
            ));
        }
        let controller = self
            .controller
            .as_ref()
            .ok_or_else(|| Error::InterfaceError("No controller available".to_owned()))?;
        // SAFETY: this live COM controller belongs to the verified owner thread.
        // Each output pointer addresses a valid fixed SDK slot for the call only.
        unsafe {
            let raw_count = controller.getParameterCount();
            let count = usize::try_from(raw_count).map_err(|_| {
                Error::InvalidParameter("negative native parameter count".to_owned())
            })?;
            if count > maximum {
                return Err(Error::InvalidParameter(
                    "native parameter count exceeds admitted bound".to_owned(),
                ));
            }
            for index in 0..raw_count {
                *frame = crate::controller_parameters::ControllerParameterQueryFrame::default();
                if controller.getParameterInfo(index, &mut frame.info) != kResultOk {
                    return Err(Error::InvalidParameter(
                        "native parameter metadata query refused".to_owned(),
                    ));
                }
                frame.value = controller.getParamNormalized(frame.info.id);
                visitor(index as usize, frame.observation())?;
            }
            if !self.deferred_controller_sync.is_empty() {
                return Err(Error::Other(
                    "controller synchronization arrived during observation".to_owned(),
                ));
            }
            Ok(count)
        }
    }

    fn visit_parameters_bounded(
        &self,
        maximum: usize,
        frame: &mut crate::controller_parameters::ControllerParameterQueryFrame,
        visitor: &mut dyn FnMut(usize, crate::controller_parameters::ControllerParameterRef<'_>),
    ) -> Result<usize> {
        self.ensure_control_thread("bounded parameter metadata")?;
        self.drain_deferred_controller_sync();
        self.ensure_controller_parameters_ready()?;
        let Some(controller) = self.controller.as_ref() else {
            return Ok(0);
        };
        // SAFETY: the actual controller is on its verified control owner. INFO
        // writes only this reused SDK POD slot; the row borrow cannot escape.
        unsafe {
            let raw_count = controller.getParameterCount();
            if raw_count < 0 {
                return Ok(0);
            }
            if raw_count as usize > maximum {
                return Err(Error::InvalidParameter(format!(
                    "native parameter count exceeds admitted bound: reported={raw_count} maximum={maximum}"
                )));
            }
            let mut dense = 0;
            for index in 0..raw_count {
                *frame = crate::controller_parameters::ControllerParameterQueryFrame::default();
                if controller.getParameterInfo(index, &mut frame.info) != kResultOk {
                    continue;
                }
                frame.value = controller.getParamNormalized(frame.info.id);
                visitor(dense, frame.observation());
                dense += 1;
            }
            self.ensure_controller_parameters_ready()?;
            Ok(dense)
        }
    }

    fn get_all_parameters(&self) -> Result<Vec<Parameter>> {
        self.ensure_control_thread("controller parameter census")?;
        self.drain_deferred_controller_sync();
        self.ensure_controller_parameters_ready()?;
        let mut params = Vec::new();

        if let Some(ref controller) = self.controller {
            unsafe {
                let count = controller.getParameterCount();

                for i in 0..count {
                    let mut info: ParameterInfo = std::mem::zeroed();
                    if controller.getParameterInfo(i, &mut info) == kResultOk {
                        let param = Parameter {
                            id: info.id,
                            name: crate::internal::utils::vst_string_to_string(&info.title),
                            value: controller.getParamNormalized(info.id),
                            min: 0.0,
                            max: 1.0,
                            default: info.defaultNormalizedValue,
                            unit: crate::internal::utils::vst_string_to_string(&info.units),
                            step_count: info.stepCount,
                            can_automate: (info.flags
                                & ParameterInfo_::ParameterFlags_::kCanAutomate)
                                != 0,
                            is_read_only: (info.flags
                                & ParameterInfo_::ParameterFlags_::kIsReadOnly)
                                != 0,
                            is_bypass: (info.flags & ParameterInfo_::ParameterFlags_::kIsBypass)
                                != 0,
                            flags: info.flags as u32,
                        };
                        params.push(param);
                    }
                }
            }
        }

        self.ensure_controller_parameters_ready()?;
        Ok(params)
    }

    fn format_parameter(&self, id: u32, normalized: f64) -> Result<String> {
        self.ensure_control_thread("controller parameter formatting")?;
        self.drain_deferred_controller_sync();
        self.ensure_controller_parameters_ready()?;
        if let Some(ref controller) = self.controller {
            unsafe {
                let mut buf: String128 = std::mem::zeroed();
                if controller.getParamStringByValue(id, normalized, &mut buf) == kResultOk {
                    self.ensure_controller_parameters_ready()?;
                    return Ok(crate::internal::utils::vst_string_to_string(&buf));
                }
            }
            Err(Error::InvalidParameter(format!(
                "Plugin could not format parameter {id}"
            )))
        } else {
            Err(Error::InterfaceError("No controller available".to_string()))
        }
    }

    fn process(&mut self, buffers: &mut AudioBuffers) -> Result<()> {
        self.process_fields()
            .process_buffer_view(&mut CallerAudioBuffers::Flat(buffers))
    }

    fn observe_audio_buses_bounded<'a>(
        &self,
        frame: &'a mut crate::audio::AudioBusQueryFrame,
        mut titles: Option<&mut crate::audio::AudioBusTitleVisitor<'_>>,
    ) -> std::result::Result<
        crate::audio::AudioBusObservationRef<'a>,
        crate::audio::AudioBusObservationError,
    > {
        use crate::audio::{
            AudioBusObservationError as Stage, AudioBusRole, BusDirection,
            NativeAudioBusConstraint, SpeakerArrangement, MAX_OBSERVED_AUDIO_BUSES,
        };
        if self.is_processing && titles.is_none() {
            return Err(Stage::Metadata(Error::Other(
                "cannot query native bus metadata while processing".to_owned(),
            )));
        }
        self.ensure_control_thread("native audio-bus metadata")
            .map_err(Stage::Metadata)?;
        let mut metadata = |direction: BusDirection,
                            info: &mut BusInfo,
                            rows: &mut [NativeAudioBusConstraint; MAX_OBSERVED_AUDIO_BUSES]|
         -> Result<usize> {
            let native_direction = match direction {
                BusDirection::Input => sdk_enum_i32(kInput),
                BusDirection::Output => sdk_enum_i32(kOutput),
            };
            // SAFETY: live control-owner component and direction-local native index.
            let count = unsafe {
                self.component
                    .getBusCount(sdk_enum_i32(kAudio), native_direction)
            };
            if !(0..=MAX_OBSERVED_AUDIO_BUSES as i32).contains(&count) {
                return Err(Error::InterfaceError(
                    "native audio-bus count exceeds the limit".to_owned(),
                ));
            }
            for index in 0..count {
                // Preserve the original fresh POD output for every native query.
                *info = unsafe { std::mem::zeroed() };
                let status = unsafe {
                    self.component
                        .getBusInfo(sdk_enum_i32(kAudio), native_direction, index, info)
                };
                if status != kResultOk
                    || info.mediaType != sdk_enum_i32(kAudio)
                    || info.direction != native_direction
                    || info.channelCount <= 0
                {
                    return Err(Error::InterfaceError(format!(
                        "invalid native audio-bus metadata at index {index}"
                    )));
                }
                let role = match info.busType {
                    value if value == sdk_enum_i32(BusTypes_::kMain) => AudioBusRole::Main,
                    value if value == sdk_enum_i32(BusTypes_::kAux) => AudioBusRole::Auxiliary,
                    _ => {
                        return Err(Error::InterfaceError(
                            "unknown native audio-bus role".to_owned(),
                        ))
                    }
                };
                rows[index as usize] = NativeAudioBusConstraint {
                    role,
                    channel_count: info.channelCount as usize,
                };
                if let Some(visitor) = titles.as_deref_mut() {
                    visitor(direction, index as usize, &info.name);
                }
            }
            Ok(count as usize)
        };
        frame.native_input_count = metadata(
            BusDirection::Input,
            &mut frame.info,
            &mut frame.native_inputs,
        )
        .map_err(Stage::Metadata)?;
        frame.native_output_count = metadata(
            BusDirection::Output,
            &mut frame.info,
            &mut frame.native_outputs,
        )
        .map_err(Stage::Metadata)?;

        // The second stage is exactly the current ProcessData and retained ACKs;
        // it must not issue another native count, Info or activation call.
        let data = self.process_data.as_ref().ok_or_else(|| {
            Stage::Layout(Error::Other("Process data not initialized".to_owned()))
        })?;
        let layout = |buses: &[AudioBusBuffers],
                      active: &[bool],
                      rows: &mut [AudioBusConfig; MAX_OBSERVED_AUDIO_BUSES]|
         -> Result<usize> {
            if buses.len() > MAX_OBSERVED_AUDIO_BUSES {
                return Err(Error::InterfaceError(
                    "cached audio-bus count exceeds the limit".to_owned(),
                ));
            }
            for (index, bus) in buses.iter().enumerate() {
                rows[index] = AudioBusConfig {
                    channel_count: bus.numChannels.max(0) as usize,
                    active: active.get(index).copied().unwrap_or(false),
                };
            }
            Ok(buses.len())
        };
        frame.layout_input_count = layout(
            &data.input_bus_buffers,
            &self.bus_activation.audio_inputs,
            &mut frame.layout_inputs,
        )
        .map_err(Stage::Layout)?;
        frame.layout_output_count = layout(
            &data.output_bus_buffers,
            &self.bus_activation.audio_outputs,
            &mut frame.layout_outputs,
        )
        .map_err(Stage::Layout)?;

        let arrangements = |direction: i32,
                            rows: &mut [SpeakerArrangement; MAX_OBSERVED_AUDIO_BUSES]|
         -> Result<usize> {
            // This is the original fresh census, independent of both earlier extents.
            let count = unsafe { self.component.getBusCount(sdk_enum_i32(kAudio), direction) };
            if !(0..=MAX_OBSERVED_AUDIO_BUSES as i32).contains(&count) {
                return Err(Error::InterfaceError(
                    "audio-bus arrangement count exceeds the limit".to_owned(),
                ));
            }
            for index in 0..count {
                rows[index as usize] = self.query_audio_bus_arrangement(direction, index)?;
            }
            Ok(count as usize)
        };
        frame.input_arrangement_count =
            arrangements(sdk_enum_i32(kInput), &mut frame.input_arrangements)
                .map_err(Stage::Arrangements)?;
        frame.output_arrangement_count =
            arrangements(sdk_enum_i32(kOutput), &mut frame.output_arrangements)
                .map_err(Stage::Arrangements)?;
        Ok(frame.observation())
    }

    fn native_audio_bus_info(&self) -> Result<crate::audio::NativeAudioBusInfoSet> {
        use crate::audio::{AudioBusRole, NativeAudioBusInfo, NativeAudioBusInfoSet};
        const MAX_AUDIO_BUSES: i32 = 32;
        if self.is_processing {
            return Err(Error::Other(
                "cannot query native bus metadata while processing".to_string(),
            ));
        }
        self.ensure_control_thread("native audio-bus metadata")?;
        let component = &self.component;
        // Before setup, these scalar widths describe what we may need to negotiate.
        // Bus counts still bound the inventory. Buffer construction checks the
        // negotiated widths independently before allocating sample storage.
        let prepared_bounds = self.applied_setup.and(self.processing_resource_bounds);
        let mut total = 0;
        let mut side = |direction: i32| -> Result<Vec<NativeAudioBusInfo>> {
            // SAFETY: live owning-thread component; output storage is valid for the SDK call.
            let count = unsafe { component.getBusCount(sdk_enum_i32(kAudio), direction) };
            if let Some(bounds) = self.processing_resource_bounds {
                bounds.native_buses(count)?;
            }
            if !(0..=MAX_AUDIO_BUSES).contains(&count) {
                return Err(Error::InterfaceError(
                    "native audio-bus count exceeds the limit".to_string(),
                ));
            }
            let mut result = Vec::with_capacity(count as usize);
            for index in 0..count {
                // SAFETY: BusInfo is an SDK POD output structure.
                let mut info: BusInfo = unsafe { std::mem::zeroed() };
                // SAFETY: bounded native index and valid BusInfo output pointer.
                let status = unsafe {
                    component.getBusInfo(sdk_enum_i32(kAudio), direction, index, &mut info)
                };
                if status != kResultOk
                    || info.mediaType != sdk_enum_i32(kAudio)
                    || info.direction != direction
                    || info.channelCount <= 0
                {
                    return Err(Error::InterfaceError(format!(
                        "invalid native audio-bus metadata at index {index}"
                    )));
                }
                let role = match info.busType {
                    value if value == sdk_enum_i32(BusTypes_::kMain) => AudioBusRole::Main,
                    value if value == sdk_enum_i32(BusTypes_::kAux) => AudioBusRole::Auxiliary,
                    _ => {
                        return Err(Error::InterfaceError(
                            "unknown native audio-bus role".to_string(),
                        ))
                    }
                };
                if let Some(bounds) = prepared_bounds {
                    let channels = info.channelCount as usize;
                    bounds.channels(channels)?;
                    total = crate::audio::processing_resources::add(total, channels)?;
                    bounds.total(total)?;
                }
                result.push(NativeAudioBusInfo {
                    role,
                    name: crate::internal::utils::vst_string_to_string(&info.name),
                    channel_count: info.channelCount as usize,
                    default_active: info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE != 0,
                });
            }
            Ok(result)
        };
        Ok(NativeAudioBusInfoSet {
            inputs: side(sdk_enum_i32(kInput))?,
            outputs: side(sdk_enum_i32(kOutput))?,
        })
    }

    fn native_event_bus_info(&self) -> Result<crate::audio::NativeEventBusInfoSet> {
        if thread::current().id() != self.control_thread {
            return Err(Error::NativeEvent(NativeEventError::WrongThread));
        }
        if self.is_processing {
            return Err(Error::NativeEvent(NativeEventError::QueryWhileProcessing));
        }
        census_native_event_buses(&self.component, &self.bus_activation)
    }

    fn visit_native_event_bus_constraints(
        &self,
        visitor: &mut dyn FnMut(
            crate::audio::BusDirection,
            usize,
            crate::audio::NativeEventBusRole,
            usize,
            bool,
            bool,
        ) -> Result<()>,
    ) -> Result<()> {
        if thread::current().id() != self.control_thread {
            return Err(Error::NativeEvent(NativeEventError::WrongThread));
        }
        if self.is_processing {
            return Err(Error::NativeEvent(NativeEventError::QueryWhileProcessing));
        }
        walk_native_event_bus_constraints(&self.component, &self.bus_activation, visitor)
    }

    fn process_bus_audio_with_note_events(
        &mut self,
        buffers: &mut BusAudioBuffers,
        events: &[PluginEvent],
    ) -> Result<()> {
        self.process_fields()
            .process_checked_note_buffers(buffers, events, &[], None)
    }

    fn process_bus_audio_with_tempo_changes(
        &mut self,
        buffers: &mut BusAudioBuffers,
        notes: Option<&[PluginEvent]>,
        changes: &[ProcessTempoChange],
    ) -> Result<()> {
        self.process_fields()
            .process_tempo_buffers(buffers, notes, changes, None)
    }

    fn process_bus_audio_visiting_output_events(
        &mut self,
        buffers: &mut BusAudioBuffers,
        notes: Option<&[PluginEvent]>,
        changes: &[ProcessTempoChange],
        output: &mut dyn FnMut(PluginEvent) -> bool,
    ) -> Result<()> {
        self.process_fields()
            .process_tempo_buffers(buffers, notes, changes, Some(output))
    }

    fn audio_bus_layout(&self) -> Result<AudioBusLayout> {
        if let Some(bounds) = self.processing_resource_bounds {
            self.bounded_audio_bus_layout(bounds)
        } else {
            self.current_audio_bus_layout()
        }
    }

    fn process_buses(&mut self, buffers: &mut BusAudioBuffers) -> Result<()> {
        validate_process_bus_buffers(&self.process_data, &self.bus_activation, buffers)?;
        self.process_fields()
            .process_buffer_view(&mut CallerAudioBuffers::Buses(buffers))
    }

    fn reconfigure(&mut self, sample_rate: f64, block_size: usize) -> Result<()> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        if self.is_processing {
            return Err(Error::Other(
                "cannot reconfigure while processing".to_string(),
            ));
        }
        if let Some(bounds) = self.processing_resource_bounds {
            bounds.frames(block_size)?;
        }
        self.bus_activation.event_readiness = None;
        // VST3 requires the component to be inactive when setupProcessing is called.
        let was_active = self.is_active;
        if was_active {
            self.deactivate_for_configuration()?;
        }

        let (old_sr, old_bs) = (self.sample_rate, self.block_size);
        self.sample_rate = sample_rate;
        self.block_size = block_size;

        // Re-run setupProcessing and rebuild process data / buffers for the new size. On
        // failure restore the cached config so it stays consistent with the still-current
        // (previous) process_data — `process_data` is only swapped in on success. The
        // component is left inactive; `start_processing` reactivates and re-runs setup.
        if let Err(e) = self.setup_processing() {
            self.sample_rate = old_sr;
            self.block_size = old_bs;
            return Err(e);
        }

        if was_active {
            let result = self.set_component_active(true);
            if result != kResultOk {
                return Err(Error::Other(format!(
                    "Failed to reactivate after reconfigure: {:#x}",
                    result
                )));
            }
            self.is_active = true;
        }
        Ok(())
    }

    #[allow(clippy::unnecessary_cast)]
    fn set_process_mode(&mut self, mode: crate::plugin::ProcessMode) -> Result<()> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }

        if self.is_processing {
            return Err(Error::Other(
                "cannot set process mode while processing".to_string(),
            ));
        }
        self.validate_process_mode(mode)?;
        // VST3 requires the component inactive for setupProcessing; mirror reconfigure.
        let was_active = self.is_active;
        if was_active {
            self.deactivate_for_configuration()?;
        }

        // Store the mode first so setup_processing bakes it into BOTH ProcessSetup and
        // the freshly rebuilt process_data; restore it if setup fails so the cached mode
        // always reflects the last successfully-applied configuration.
        let old_mode = self.process_mode;
        self.process_mode = mode;
        if let Err(e) = self.setup_processing() {
            self.process_mode = old_mode;
            return Err(e);
        }

        if was_active {
            let result = self.set_component_active(true);
            if result != kResultOk {
                return Err(Error::Other(format!(
                    "Failed to reactivate after set_process_mode: {:#x}",
                    result
                )));
            }
            self.is_active = true;
        }
        Ok(())
    }

    fn bus_arrangements(&self) -> Result<crate::audio::BusArrangements> {
        if let Some(bounds) = self.processing_resource_bounds {
            return self.bounded_bus_arrangements(bounds);
        }
        use crate::audio::SpeakerArrangement;
        unsafe {
            let read = |dir: i32| -> Result<Vec<SpeakerArrangement>> {
                let count = self.component.getBusCount(sdk_enum_i32(kAudio), dir);
                let mut arrangements = Vec::with_capacity(count.max(0) as usize);
                for index in 0..count {
                    arrangements.push(self.query_audio_bus_arrangement(dir, index)?);
                }
                Ok(arrangements)
            };
            Ok(crate::audio::BusArrangements {
                inputs: read(sdk_enum_i32(kInput))?,
                outputs: read(sdk_enum_i32(kOutput))?,
            })
        }
    }

    fn set_bus_arrangements(
        &mut self,
        inputs: &[crate::audio::SpeakerArrangement],
        outputs: &[crate::audio::SpeakerArrangement],
    ) -> Result<()> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        if self.is_processing {
            return Err(Error::Other(
                "cannot set bus arrangements while processing".to_string(),
            ));
        }
        if let Some(bounds) = self.processing_resource_bounds {
            bounds.buses(inputs.len())?;
            bounds.buses(outputs.len())?;
            let mut total = 0;
            for row in inputs.iter().chain(outputs) {
                let channels = row.channel_count();
                bounds.channels(channels)?;
                total = crate::audio::processing_resources::add(total, channels)?;
                bounds.total(total)?;
            }
        }
        let raw = |rows: &[crate::audio::SpeakerArrangement]| -> Result<Vec<u64>> {
            if self.processing_resource_bounds.is_some() {
                let mut result = crate::audio::processing_resources::vector(rows.len())?;
                for row in rows {
                    result.push(row.raw());
                }
                Ok(result)
            } else {
                Ok(rows.iter().map(|row| row.raw()).collect())
            }
        };
        let mut in_raw = raw(inputs)?;
        let mut out_raw = raw(outputs)?;
        self.bus_activation.event_readiness = None;
        unsafe {
            // VST3 requires the component inactive for setBusArrangements + setupProcessing.
            let was_active = self.is_active;
            if was_active {
                self.deactivate_for_configuration()?;
            }

            let arrangement_result = self.processor.setBusArrangements(
                in_raw.as_mut_ptr(),
                in_raw.len() as i32,
                out_raw.as_mut_ptr(),
                out_raw.len() as i32,
            );
            if arrangement_result == kResultFalse {
                if was_active {
                    let result = self.set_component_active(true);
                    self.is_active = result == kResultOk;
                }
                return Err(Error::Other(
                    "plugin declined the requested bus arrangements".to_string(),
                ));
            }
            if arrangement_result != kResultOk && arrangement_result != kResultTrue {
                if was_active {
                    let result = self.set_component_active(true);
                    self.is_active = result == kResultOk;
                }
                return Err(Error::InterfaceError(format!(
                    "setBusArrangements failed: {arrangement_result:#x}"
                )));
            }

            self.setup_processing()?;

            if was_active {
                let result = self.set_component_active(true);
                if result != kResultOk {
                    return Err(Error::Other(format!(
                        "Failed to reactivate after set_bus_arrangements: {:#x}",
                        result
                    )));
                }
                self.is_active = true;
            }
        }
        Ok(())
    }

    fn set_bus_active(
        &mut self,
        media_type: crate::audio::MediaType,
        direction: crate::audio::BusDirection,
        bus_index: i32,
        active: bool,
    ) -> Result<()> {
        use crate::audio::{BusDirection, MediaType};
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        if self.is_processing {
            return Err(Error::Other(
                "cannot activate a bus while processing".to_string(),
            ));
        }
        if media_type == crate::audio::MediaType::Event {
            if thread::current().id() != self.control_thread {
                return Err(Error::NativeEvent(NativeEventError::WrongThread));
            }
            activate_checked_event_bus(
                &self.component,
                &self._host_app,
                &mut self.bus_activation,
                &mut self.is_active,
                direction,
                bus_index,
                active,
            )?;
            if direction == BusDirection::Input {
                self.refresh_program_change_cache();
            }
            return Ok(());
        }
        // VST3 bus activation requires the component inactive (it's a setup-time operation).
        let media = match media_type {
            MediaType::Audio => sdk_enum_i32(kAudio),
            MediaType::Event => sdk_enum_i32(kEvent),
        };
        let dir = match direction {
            BusDirection::Input => sdk_enum_i32(kInput),
            BusDirection::Output => sdk_enum_i32(kOutput),
        };
        unsafe {
            let count = self.component.getBusCount(media, dir);
            if bus_index < 0 || bus_index >= count {
                return Err(Error::InvalidParameter(format!(
                    "bus index {bus_index} out of range for {media_type:?} {direction:?} \
                     bus (count {count})"
                )));
            }

            if let Some(bounds) = self.processing_resource_bounds {
                bounds.native_buses(count)?;
            }

            let was_active = self.is_active;
            if was_active {
                self.set_component_active(false);
                self.is_active = false;
            }

            let result = self
                .component
                .activateBus(media, dir, bus_index, active as u8);

            let update_result = if result == kResultOk {
                let states = match direction {
                    BusDirection::Input => &mut self.bus_activation.audio_inputs,
                    BusDirection::Output => &mut self.bus_activation.audio_outputs,
                };
                if let Some(state) = states.get_mut(bus_index as usize) {
                    *state = active;
                }
                if media_type == MediaType::Audio && self.applied_setup.is_some() {
                    self.create_process_data()
                } else {
                    Ok(())
                }
            } else {
                Err(Error::Other(format!(
                    "activateBus failed for {media_type:?} {direction:?} bus {bus_index}: \
                     {result:#x}"
                )))
            };

            if was_active {
                let reactivate = self.set_component_active(true);
                if reactivate != kResultOk {
                    return Err(Error::Other(format!(
                        "Failed to reactivate after set_bus_active: {reactivate:#x}"
                    )));
                }
                self.is_active = true;
            }

            update_result?;
        }
        Ok(())
    }

    fn send_midi_event(&mut self, event: MidiEvent) -> Result<()> {
        self.send_midi_event_at(event, 0)
    }

    fn send_midi_event_at(&mut self, event: MidiEvent, sample_offset: i32) -> Result<()> {
        // Floor to non-negative (the VST3 SDK treats a negative sampleOffset as undefined);
        // `process()` additionally clamps queued offsets to the actual block length.
        let sample_offset = sample_offset.max(0);
        unsafe {
            let mut vst_event: Event = std::mem::zeroed();
            vst_event.busIndex = 0;
            vst_event.sampleOffset = sample_offset;
            vst_event.ppqPosition = 0.0;
            vst_event.flags = Event_::EventFlags_::kIsLive as u16;

            match event {
                MidiEvent::NoteOn {
                    channel,
                    note,
                    velocity,
                } => {
                    let index = channel.as_index() as usize * 128 + note as usize;
                    let released = write_midi_note_on(&mut vst_event, channel, note, velocity);
                    self.ordinary_note_counts[index] = if released {
                        self.ordinary_note_counts[index].saturating_sub(1)
                    } else {
                        self.ordinary_note_counts[index].saturating_add(1)
                    };
                }
                MidiEvent::NoteOff {
                    channel,
                    note,
                    velocity,
                } => {
                    let index = channel.as_index() as usize * 128 + note as usize;
                    self.ordinary_note_counts[index] =
                        self.ordinary_note_counts[index].saturating_sub(1);
                    write_note_off_event(&mut vst_event, channel, note, velocity);
                }
                MidiEvent::ControlChange {
                    channel,
                    controller,
                    value,
                } => {
                    return self.queue_mapped_midi_controller(
                        channel,
                        controller as u16,
                        value as f64 / 127.0,
                        sample_offset,
                    );
                }
                MidiEvent::PitchBend { channel, value } => {
                    return self.queue_mapped_midi_controller(
                        channel,
                        ControllerNumbers_::kPitchBend as u16,
                        value as f64 / 16_383.0,
                        sample_offset,
                    );
                }
                MidiEvent::ChannelAftertouch { channel, pressure } => {
                    return self.queue_mapped_midi_controller(
                        channel,
                        ControllerNumbers_::kAfterTouch as u16,
                        pressure as f64 / 127.0,
                        sample_offset,
                    );
                }
                MidiEvent::PolyAftertouch {
                    channel,
                    note,
                    pressure,
                } => {
                    // Per-note pressure maps to a first-class VST3 poly-pressure event.
                    vst_event.r#type = kPolyPressureEvent as u16;
                    vst_event.__field0.polyPressure.channel = channel.as_index() as i16;
                    vst_event.__field0.polyPressure.pitch = note as i16;
                    vst_event.__field0.polyPressure.pressure = pressure as f32 / 127.0;
                    vst_event.__field0.polyPressure.noteId = -1;
                }
                MidiEvent::ProgramChange { channel, program } => {
                    // Prefer the channel-aware IMidiMapping route. Multi-timbral instruments
                    // commonly expose kCtrlProgramChange there without publishing their patch
                    // banks through IUnitInfo (OsTIrus is one example).
                    let midi = self
                        ._host_app
                        .consumes_plugin_interface(crate::PluginInterface::MidiMapping);
                    let units = self
                        ._host_app
                        .consumes_plugin_interface(crate::PluginInterface::UnitInfo);
                    if !midi && !units {
                        return Err(Error::InterfaceNotConsumed(
                            crate::PluginInterface::MidiMapping,
                        ));
                    }
                    self.service_control_thread_caches();
                    let controller = ControllerNumbers_::kCtrlProgramChange as u16;
                    if midi
                        && self
                            .checked_midi_cc_to_parameter(0, channel.as_index() as i16, controller)?
                            .is_some()
                    {
                        return self.queue_mapped_midi_controller(
                            channel,
                            controller,
                            program as f64 / 127.0,
                            sample_offset,
                        );
                    }

                    if units {
                        let routes = self.program_change_routes()?;
                        if let Some((id, value)) = routes
                            .target(0, channel.as_index() as i16)
                            .and_then(|target| {
                                target
                                    .normalized(u32::from(program))
                                    .map(|value| (target.param_id, value))
                            })
                        {
                            self.queue_processor_parameter_at(id, value, sample_offset)?;
                        }
                    }
                    return Ok(());
                }
            }

            self.input_events.add_raw_event(&vst_event);
        }
        Ok(())
    }

    fn send_plugin_event(&mut self, event: PluginEvent) -> Result<()> {
        if matches!(
            &event.data,
            crate::midi::PluginEventData::NoteExpressionValue { .. }
                | crate::midi::PluginEventData::NoteExpressionText { .. }
                | crate::midi::PluginEventData::NoteExpressionIntValue { .. }
        ) {
            self._host_app
                .require_plugin_interface(crate::PluginInterface::NoteExpressionController)?;
        }
        self.input_events.add_event(event);
        Ok(())
    }

    fn processing_state(&self) -> bool {
        self.is_processing
    }

    fn start_processing(&mut self) -> Result<()> {
        self.bus_activation.event_readiness = None;
        unsafe {
            // The configuration may have moved since the last setup (`set_audio_config` after
            // load, or a device change), and a plugin sizes its DSP buffers when it goes active,
            // from the ProcessSetup it was last given. So apply a changed configuration the way
            // `reconfigure` does — deactivate, set up, reactivate — rather than calling
            // setupProcessing on a running component, which VST3 forbids. An unchanged
            // configuration needs no setup at all: the plugin still has it.
            if self.applied_setup != Some(self.current_setup()) {
                if self.pending_processor_parameter_input()? {
                    return Err(Error::PendingParameterDelivery);
                }
                if self.is_active {
                    self.deactivate_for_configuration()?;
                }
                self.setup_processing()?;
            }

            if !self.is_active {
                self.activate()?;
            }

            // Start processing. `setProcessing` is an optional notification — a plugin
            // may return kNotImplemented (e.g. u-he), which is not an error: it simply
            // doesn't need the start/stop signal and still processes audio normally.
            // Cold owning-thread validation grants only the new checked API.
            // Legacy start retains its historical return semantics.
            let event_readiness = self.checked_event_readiness();
            let result = self.processor.setProcessing(1);
            if result != kResultOk && result != kNotImplemented {
                return Err(Error::Other(format!(
                    "Failed to start processing: {:#x}",
                    result
                )));
            }

            self.is_processing = true;
            self.bus_activation.event_readiness = Some(event_readiness);
            log::debug!("Plugin processing started successfully");
            Ok(())
        }
    }

    fn stop_processing(&mut self) -> Result<()> {
        self.bus_activation.event_readiness = None;
        unsafe {
            if self.is_processing {
                let result = self.processor.setProcessing(0);
                if result != kResultOk && result != kNotImplemented {
                    return Err(Error::Other(format!(
                        "Failed to stop processing: {result:#x}"
                    )));
                }
                self.is_processing = false;
            }

            if self.is_active {
                self.deactivate_for_configuration()?;
            }

            // Nothing can still be sounding, so no note-on is outstanding.
            self.active_notes.clear();

            Ok(())
        }
    }

    fn native_editor_pending_detach(&self) -> Option<crate::error::EditorDetachStage> {
        self.plugin_view.pending_detach()
    }

    fn has_editor(&self) -> bool {
        has_editor_view(self.info.has_gui, &self.plugin_view, &self.controller)
    }

    fn open_editor(&mut self, parent: *mut std::ffi::c_void) -> Result<()> {
        self.editor_fields().open_editor(parent)
    }

    fn close_editor(&mut self) -> Result<()> {
        self.editor_fields().close_editor()
    }

    #[cfg(target_os = "linux")]
    fn service_run_loop(&mut self) {
        if let Err(error) = self.editor_fields().service_run_loop() {
            log::error!("failed to service native run loop: {error}");
        }
    }

    fn get_editor_size(&self) -> Result<(i32, i32)> {
        query_editor_size(&self.plugin_view, &self.controller)
    }

    fn editor_can_resize(&self) -> bool {
        can_resize_editor(&self.plugin_view, &self.controller)
    }

    fn resize_editor(&mut self, width: i32, height: i32) -> Result<(i32, i32)> {
        self.editor_fields().resize_editor(width, height)
    }

    fn set_editor_scale_factor(&mut self, factor: f32) -> Result<bool> {
        self.editor_fields().set_editor_scale_factor(factor)
    }

    fn get_parameter_changes(&self) -> Vec<(u32, f64)> {
        self.get_parameter_changes()
    }

    fn editor_capture_source_status_since(
        &self,
        revision: u64,
    ) -> Result<Option<crate::plugin::NativeEditorEventSourceStatus>> {
        self.ensure_control_thread("native editor capture source coherence")?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.editor_capture_source_status_since(revision))
    }

    fn editor_event_source_status(&self) -> Result<crate::plugin::NativeEditorEventSourceStatus> {
        self.ensure_control_thread("native editor source observation")?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.editor_event_source_status())
    }

    fn pending_processor_parameter_input(&self) -> Result<bool> {
        self.ensure_control_thread("processor input observation")?;
        if !self.pending_param_changes.is_empty() {
            return Ok(true);
        }
        self.process_data.as_ref().map_or(Ok(false), |data| {
            data.input_param_changes.has_active_points()
        })
    }

    fn pending_controller_parameter_input(&self) -> Result<bool> {
        self.ensure_control_thread("controller input observation")?;
        Ok(!self.deferred_controller_sync.is_empty())
    }

    fn initial_parameter_source(
        &self,
        cohort: crate::plugin::RestartCohort,
        saved_references_absent: bool,
    ) -> std::result::Result<
        crate::plugin::NativeEditorEventSourceStatus,
        crate::initial_parameter_input::InitialParameterHandoffError,
    > {
        self.component_handler
            .as_ref()
            .ok_or(crate::initial_parameter_input::InitialParameterHandoffError::Unsupported)?
            .initial_parameter_source(cohort, saved_references_absent)
    }

    fn handoff_initial_parameter_input(
        &mut self,
        cohort: crate::plugin::RestartCohort,
        source: crate::plugin::NativeEditorEventSourceStatus,
        values: &[crate::initial_parameter_input::InitialParameterValue],
        grant: crate::initial_parameter_input::InitialParameterStorage,
        saved_references_absent: bool,
    ) -> std::result::Result<(), crate::initial_parameter_input::InitialParameterHandoffError> {
        use crate::initial_parameter_input::InitialParameterHandoffError as Failure;
        if thread::current().id() != self.control_thread {
            return Err(Failure::WrongThread);
        }
        if !self.pending_param_changes.is_empty() {
            return Err(Failure::InputPending);
        }
        if cohort.flags().param_titles_changed() && !self.refresh_program_change_cache() {
            return Err(Failure::CohortChanged);
        }
        let data = self.process_data.as_ref().ok_or(Failure::Unsupported)?;
        self.component_handler
            .as_ref()
            .ok_or(Failure::Unsupported)?
            .handoff_initial_parameters_with_reference_policy(
                &data.input_param_changes,
                cohort,
                source,
                values,
                grant,
                saved_references_absent,
            )
    }

    fn observe_editor_source_bounded(
        &self,
        maximum: usize,
        events: &mut Vec<crate::plugin::NativeEditorEvent>,
        feedback: &mut Vec<(u32, f64)>,
    ) -> Result<crate::plugin::NativeEditorEventSourceStatus> {
        self.ensure_control_thread("bounded native editor source observation")?;
        self.component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_owned()))?
            .observe_editor_source_bounded(maximum, events, feedback)
    }

    fn take_editor_events(&mut self) -> Result<crate::plugin::NativeEditorEventDrain> {
        self.ensure_control_thread("native editor event drain")?;
        self.service_control_thread_caches();
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.take_editor_events())
    }

    fn take_host_notifications(&mut self) -> Vec<crate::plugin::HostNotification> {
        let mut notifications = self
            .component_handler
            .as_ref()
            .map(|handler| handler.take_host_notifications())
            .unwrap_or_default();
        notifications.extend(self._host_app.take_progress_notifications());
        if notifications
            .iter()
            .any(crate::plugin::HostNotification::invalidates_unit_cache)
        {
            *self
                .unit_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = None;
            // Mark the program-change table stale rather than clearing it: an emptied table
            // silently turns every MIDI ProgramChange into a no-op until something else happens
            // to rebuild it, whereas a stale table still routes to the previous parameter.
            self.dirty_caches.program_change = true;
        }
        self.service_control_thread_caches();
        notifications
    }

    fn take_data_exchange_blocks(&mut self) -> Vec<crate::plugin::DataExchangeBlock> {
        self._host_app.take_data_exchange_blocks()
    }

    fn execute_context_menu_item(&mut self, menu_id: u64, item_id: u32) -> Result<()> {
        self.component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?
            .execute_context_menu_item(menu_id, item_id)
    }

    fn dismiss_context_menu(&mut self, menu_id: u64) -> Result<()> {
        self.component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?
            .dismiss_context_menu(menu_id)
    }

    fn pending_restart_flags(&self) -> crate::plugin::RestartFlags {
        self.component_handler
            .as_ref()
            .map(|handler| handler.pending_restart_flags())
            .unwrap_or_default()
    }

    fn pending_restart_cohort(&self) -> Option<crate::plugin::RestartCohort> {
        self.component_handler
            .as_ref()
            .map(|handler| handler.pending_restart_cohort())
    }

    fn audio_bus_title_revision(&self) -> Option<u64> {
        Some(self.component_handler.as_ref()?.audio_bus_title_revision())
    }

    fn note_expression_revision(&self) -> Result<Option<u64>> {
        let revision = self
            .component_handler
            .as_ref()
            .map(|handler| handler.note_expression_revision());
        if revision == Some(u64::MAX) {
            return Err(Error::Other(
                "VST3 Note Expression revision exhausted".into(),
            ));
        }
        Ok(revision)
    }

    fn capture_restart_source_witness(
        &self,
    ) -> std::result::Result<crate::plugin::RestartSourceWitness, crate::plugin::RestartSourceError>
    {
        use crate::plugin::RestartSourceError as Failure;
        if thread::current().id() != self.control_thread {
            return Err(Failure::WrongThread);
        }
        let witness = self
            .component_handler
            .as_ref()
            .ok_or(Failure::Unsupported)?
            .capture_restart_source_witness(self.native_editor_owner)?;
        // The mutable settlement verifies the current program directory before
        // retiring a title/parameter-information cohort.
        Ok(witness)
    }

    fn settle_restart_source_prefix(
        &mut self,
        witness: crate::plugin::RestartSourceWitness,
    ) -> std::result::Result<
        crate::plugin::RestartSourceSettlement,
        crate::plugin::RestartSourceError,
    > {
        use crate::plugin::RestartSourceError as Failure;
        if thread::current().id() != self.control_thread {
            return Err(Failure::WrongThread);
        }
        if witness.owner() != self.native_editor_owner {
            return Err(Failure::Conflict);
        }
        if witness.cohort().flags().param_titles_changed() && !self.refresh_program_change_cache() {
            return Err(Failure::Unsupported);
        }
        self.component_handler
            .as_ref()
            .ok_or(Failure::Unsupported)?
            .settle_restart_source_prefix(self.native_editor_owner, witness)
    }

    fn retire_restart_cohort(&mut self, expected: crate::plugin::RestartCohort) -> Result<bool> {
        self.ensure_control_thread("native restart cohort retirement")?;
        if self.pending_restart_cohort() != Some(expected) {
            return Ok(false);
        }
        let flags = expected.flags();
        if flags.midi_cc_assignment_changed()
            || flags.param_id_mapping_changed()
            || flags.io_changed()
        {
            self.refresh_midi_mapping_cache();
        }
        if (flags.midi_cc_assignment_changed()
            || flags.param_id_mapping_changed()
            || flags.param_titles_changed()
            || flags.io_changed())
            && !self.refresh_program_change_cache()
        {
            return Ok(false);
        }
        // A callback during enumeration represents a new cohort and cannot be retired here.
        Ok(self
            .component_handler
            .as_ref()
            .is_some_and(|handler| handler.retire_restart_cohort(expected)))
    }

    fn claim_retired_restart_serial(&mut self, serial: u32) -> Result<bool> {
        self.ensure_control_thread("native retired restart serial claim")?;
        Ok(self
            .component_handler
            .as_ref()
            .is_some_and(|handler| handler.claim_retired_restart_serial(serial)))
    }

    fn take_restart_flags(&mut self) -> crate::plugin::RestartFlags {
        let flags = self
            .component_handler
            .as_ref()
            .map(|h| h.take_restart_flags())
            .unwrap_or_default();
        // `restartComponent` can arrive on any thread, and rebuilding these tables is a burst of
        // main-thread-domain controller calls (including the MIDI assignment table).
        // So record what went stale and let the control thread rebuild.
        if flags.midi_cc_assignment_changed()
            || flags.param_id_mapping_changed()
            || flags.io_changed()
        {
            self.dirty_caches.midi_mapping = true;
        }
        if flags.midi_cc_assignment_changed()
            || flags.param_id_mapping_changed()
            || flags.param_titles_changed()
        {
            self.dirty_caches.program_change = true;
        }
        self.service_control_thread_caches();
        flags
    }

    fn service_host_requests(&mut self) -> Result<crate::plugin::RestartFlags> {
        if thread::current().id() != self.control_thread {
            return Err(Error::Other(
                "restart requests must be serviced on the plugin control thread".to_string(),
            ));
        }

        // Keep the original request cohort intact if its required queue/native
        // replacement cannot yet preserve real processor input obligations.
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        let flags = self.take_restart_flags();
        if !flags.latency_changed() && !flags.io_changed() {
            return Ok(flags);
        }

        unsafe {
            let was_processing = self.is_processing;
            let was_active = self.is_active;

            if was_processing {
                let result = self.processor.setProcessing(0);
                if result != kResultOk && result != kNotImplemented {
                    return Err(Error::Other(format!(
                        "failed to suspend processing for restartComponent: {result:#x}"
                    )));
                }
                self.is_processing = false;
            }

            if was_active {
                let result = self.set_component_active(false);
                if result != kResultOk {
                    if was_processing {
                        let resume = self.processor.setProcessing(1);
                        self.is_processing = resume == kResultOk || resume == kNotImplemented;
                    }
                    return Err(Error::Other(format!(
                        "failed to deactivate for restartComponent: {result:#x}"
                    )));
                }
                self.is_active = false;
            }

            let apply_result = if flags.io_changed()
                && self.load_preparation == crate::host::PluginLoadPreparation::Deferred
            {
                self.setup_processing()
            } else if flags.io_changed() {
                match Self::activate_default_buses_with_bounds(
                    &self.component,
                    self.processing_resource_bounds,
                ) {
                    Ok(activation) => {
                        self.bus_activation = activation;
                        self.negotiate_default_bus_arrangements()
                            .and_then(|()| self.setup_processing())
                    }
                    Err(error) => Err(error),
                }
            } else {
                Ok(())
            };

            let reactivate_result = if was_active { self.activate() } else { Ok(()) };

            let resume_result = if was_processing && reactivate_result.is_ok() {
                let result = self.processor.setProcessing(1);
                if result == kResultOk || result == kNotImplemented {
                    self.is_processing = true;
                    Ok(())
                } else {
                    Err(Error::Other(format!(
                        "failed to resume processing after restartComponent: {result:#x}"
                    )))
                }
            } else {
                Ok(())
            };

            apply_result?;
            reactivate_result?;
            resume_result?;
        }

        Ok(flags)
    }

    fn take_output_events(&self) -> Vec<PluginEvent> {
        crate::plugin::queued_output_prefix(&self.output_events_owned).collect()
    }

    fn output_midi_handle(&self) -> Option<crate::plugin::OutputMidiConsumer> {
        Some(crate::plugin::OutputMidiConsumer::from_queue(
            self.output_events_owned.clone(),
        ))
    }

    fn output_event_handle(&self) -> Option<crate::plugin::OutputEventConsumer> {
        Some(crate::plugin::OutputEventConsumer::from_queue(
            self.output_events_owned.clone(),
        ))
    }

    fn take_editor_resize_request(&self) -> Option<(i32, i32)> {
        self.editor_resize.lock().ok().and_then(|mut s| s.take())
    }

    fn latency_samples(&self) -> u32 {
        unsafe { self.processor.getLatencySamples() }
    }

    fn tail_samples(&self) -> u32 {
        unsafe { self.processor.getTailSamples() }
    }

    fn midi_cc_to_parameter(&self, bus: i32, channel: i16, cc: u16) -> Option<u32> {
        // Legacy compatibility only; sensitive consumers use checked.
        self.checked_midi_cc_to_parameter(bus, channel, cc)
            .ok()
            .flatten()
    }
    fn program_change_routes(&mut self) -> Result<crate::plugin::ProgramChangeRoutes> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        self.service_control_thread_caches();
        self.component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".into()))?
            .snapshot_program_routes()
    }
    fn checked_midi_cc_to_parameter(&self, bus: i32, channel: i16, cc: u16) -> Result<Option<u32>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::MidiMapping)?;
        Ok(self.midi_mapping_cache.get(bus, channel, cc))
    }

    fn note_on(
        &mut self,
        channel: MidiChannel,
        note: u8,
        velocity: u8,
        sample_offset: i32,
    ) -> Result<crate::midi::NoteId> {
        let id = self.next_note_id;
        self.next_note_id = self.next_note_id.wrapping_add(1).max(1);
        // Remember which (channel, pitch) this id stands for. VST3 note-off carries both the
        // noteId *and* the pitch/channel, and plugins that don't track note ids (most non-MPE
        // synths) match the release by pitch — so `note_off` has to reproduce them.
        if self.active_notes.len() >= MAX_TRACKED_NOTES {
            // Full only if a caller started notes it never released (a MIDI panic sends CCs, not
            // note-offs, so entries can also be left behind that way). Evict one in O(1) rather
            // than refusing to track, so new notes keep getting correct releases.
            self.active_notes.swap_remove(0);
        }
        self.active_notes
            .push((id, channel.as_index() as i16, note as i16));
        unsafe {
            let mut ev: Event = std::mem::zeroed();
            ev.busIndex = 0;
            ev.sampleOffset = sample_offset.max(0);
            ev.flags = Event_::EventFlags_::kIsLive as u16;
            ev.r#type = kNoteOnEvent as u16;
            ev.__field0.noteOn.channel = channel.as_index() as i16;
            ev.__field0.noteOn.pitch = note as i16;
            ev.__field0.noteOn.velocity = velocity as f32 / 127.0;
            ev.__field0.noteOn.noteId = id;
            self.input_events.add_raw_event(&ev);
        }
        Ok(crate::midi::NoteId(id))
    }

    fn note_off(&mut self, id: crate::midi::NoteId, sample_offset: i32) -> Result<()> {
        // Recover the note's channel and pitch from the note-on. Without them the event carries
        // pitch 0 on channel 1, which any synth matching releases by pitch ignores — leaving the
        // real note sounding forever.
        let tracked = self
            .active_notes
            .iter()
            .position(|&(tracked_id, _, _)| tracked_id == id.0)
            .map(|i| self.active_notes.swap_remove(i));
        unsafe {
            let mut ev: Event = std::mem::zeroed();
            ev.busIndex = 0;
            ev.sampleOffset = sample_offset.max(0);
            ev.flags = Event_::EventFlags_::kIsLive as u16;
            ev.r#type = kNoteOffEvent as u16;
            ev.__field0.noteOff.noteId = id.0;
            if let Some((_, channel, pitch)) = tracked {
                ev.__field0.noteOff.channel = channel;
                ev.__field0.noteOff.pitch = pitch;
            }
            // A release velocity of 0 is the SDK's own default for "unspecified".
            self.input_events.add_raw_event(&ev);
        }
        Ok(())
    }

    fn send_note_expression(
        &mut self,
        id: crate::midi::NoteId,
        kind: crate::midi::NoteExpressionType,
        value: f64,
        sample_offset: i32,
    ) -> Result<()> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::NoteExpressionController)?;
        unsafe {
            let mut ev: Event = std::mem::zeroed();
            ev.busIndex = 0;
            ev.sampleOffset = sample_offset.max(0);
            ev.flags = Event_::EventFlags_::kIsLive as u16;
            ev.r#type = kNoteExpressionValueEvent as u16;
            ev.__field0.noteExpressionValue.typeId = kind.type_id();
            ev.__field0.noteExpressionValue.noteId = id.0;
            ev.__field0.noteExpressionValue.value = value.clamp(0.0, 1.0);
            self.input_events.add_raw_event(&ev);
        }
        Ok(())
    }

    fn note_expressions(
        &self,
        bus: i32,
        channel: i16,
    ) -> Result<Vec<crate::midi::NoteExpressionInfo>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::NoteExpressionController)?;
        if thread::current().id() != self.control_thread {
            return Err(Error::NativeEvent(NativeEventError::WrongThread));
        }
        if self.is_processing {
            return Err(Error::NativeEvent(NativeEventError::QueryWhileProcessing));
        }
        query_note_expressions(
            self.controller.as_ref(),
            self.component_handler.as_ref(),
            &self.bus_activation.event_inputs,
            bus,
            channel,
        )
    }

    fn get_units(&self) -> Result<Vec<crate::plugin::PluginUnit>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        use crate::plugin::PluginUnit;
        if thread::current().id() != self.control_thread {
            return Err(Error::Other(
                "unit metadata must be queried on the plugin control thread".to_string(),
            ));
        }
        if let Some(units) = self
            .unit_cache
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
            .cloned()
        {
            return Ok(units);
        }
        let Some(ref controller) = self.controller else {
            return Ok(Vec::new());
        };
        // IUnitInfo is optional; plugins without it (no units/program lists) return empty.
        let Some(unit_info) = controller.cast::<IUnitInfo>() else {
            return Ok(Vec::new());
        };
        unsafe {
            // First resolve program lists (id -> program names), then attach to units.
            let mut lists: std::collections::HashMap<i32, Vec<String>> =
                std::collections::HashMap::new();
            let list_count = unit_info.getProgramListCount();
            for i in 0..list_count {
                let mut pl: ProgramListInfo = std::mem::zeroed();
                if unit_info.getProgramListInfo(i, &mut pl) != kResultOk {
                    continue;
                }
                let mut programs = Vec::with_capacity(pl.programCount.max(0) as usize);
                for p in 0..pl.programCount {
                    let mut name: String128 = std::mem::zeroed();
                    let s = if unit_info.getProgramName(pl.id, p, &mut name) == kResultOk {
                        crate::internal::utils::vst_string_to_string(&name)
                    } else {
                        String::new()
                    };
                    programs.push(s);
                }
                lists.insert(pl.id, programs);
            }

            let unit_count = unit_info.getUnitCount();
            let mut units = Vec::with_capacity(unit_count.max(0) as usize);
            for i in 0..unit_count {
                let mut ui: UnitInfo = std::mem::zeroed();
                if unit_info.getUnitInfo(i, &mut ui) != kResultOk {
                    continue;
                }
                let programs = lists.get(&ui.programListId).cloned().unwrap_or_default();
                units.push(PluginUnit {
                    id: ui.id,
                    parent_id: ui.parentUnitId,
                    name: crate::internal::utils::vst_string_to_string(&ui.name),
                    program_list_id: (ui.programListId >= 0).then_some(ui.programListId),
                    programs,
                });
            }
            *self
                .unit_cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = Some(units.clone());
            Ok(units)
        }
    }

    fn select_program(&mut self, unit_id: i32, program_index: i32) -> Result<()> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        self.service_control_thread_caches();
        self.ensure_control_thread("select native program")?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".into()))?;
        let mappings = program_routing::refresh(
            handler,
            self.controller.as_ref(),
            &self.bus_activation.event_inputs,
        )?;
        let target = mappings
            .iter()
            .find(|mapping| mapping.unit_id == unit_id)
            .ok_or_else(|| {
                Error::InvalidParameter(format!(
                    "unknown unit {unit_id} or no program-change parameter"
                ))
            })?
            .target();
        let normalized = u32::try_from(program_index)
            .ok()
            .and_then(|index| target.normalized(index))
            .ok_or_else(|| {
                Error::InvalidParameter(format!(
                    "program index {program_index} out of range for unit {unit_id}"
                ))
            })?;
        let param_id = target.param_id;
        // Drive both halves (controller for display, processor queue for the DSP), exactly as
        // set_parameter does — a program change is just a parameter change in VST3.
        self.set_parameter_at(param_id, normalized, 0)
    }

    fn selected_unit(&self) -> Result<Option<i32>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        if thread::current().id() != self.control_thread {
            return Err(Error::Other(
                "selected unit must be queried on the plugin control thread".to_string(),
            ));
        }
        let Some(unit_info) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IUnitInfo>())
        else {
            return Ok(None);
        };
        let unit_id = unsafe { unit_info.getSelectedUnit() };
        Ok((unit_id >= 0).then_some(unit_id))
    }

    fn select_unit(&mut self, unit_id: i32) -> Result<()> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        if thread::current().id() != self.control_thread {
            return Err(Error::Other(
                "unit selection must run on the plugin control thread".to_string(),
            ));
        }
        let unit_info = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IUnitInfo>())
            .ok_or_else(|| Error::Other("plugin does not implement IUnitInfo".to_string()))?;
        let result = unsafe { unit_info.selectUnit(unit_id) };
        if result == kResultOk {
            Ok(())
        } else {
            Err(Error::InvalidParameter(format!(
                "plugin rejected unit {unit_id}: {result:#x}"
            )))
        }
    }

    fn program_pitch_names(
        &self,
        program_list_id: i32,
        program_index: i32,
    ) -> Result<Vec<crate::plugin::ProgramPitchName>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        if program_index < 0 {
            return Err(Error::InvalidParameter(format!(
                "program index must be non-negative, got {program_index}"
            )));
        }
        if thread::current().id() != self.control_thread {
            return Err(Error::Other(
                "program pitch names must be queried on the plugin control thread".to_string(),
            ));
        }
        let Some(unit_info) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IUnitInfo>())
        else {
            return Ok(Vec::new());
        };
        unsafe {
            if unit_info.hasProgramPitchNames(program_list_id, program_index) != kResultTrue {
                return Ok(Vec::new());
            }
            let mut names = Vec::new();
            for midi_pitch in 0_i16..=127 {
                let mut name: String128 = std::mem::zeroed();
                if unit_info.getProgramPitchName(
                    program_list_id,
                    program_index,
                    midi_pitch,
                    &mut name,
                ) == kResultOk
                {
                    names.push(crate::plugin::ProgramPitchName {
                        midi_pitch,
                        name: crate::internal::utils::vst_string_to_string(&name),
                    });
                }
            }
            Ok(names)
        }
    }

    fn get_program_data(
        &self,
        program_list_id: i32,
        program_index: i32,
    ) -> Result<Option<Vec<u8>>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::ProgramListData)?;
        if program_index < 0 {
            return Err(Error::InvalidParameter(format!(
                "program index must be non-negative, got {program_index}"
            )));
        }
        self.ensure_control_thread("program data read")?;
        let Some(data_interface) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IProgramListData>())
        else {
            return Ok(None);
        };
        unsafe {
            if data_interface.programDataSupported(program_list_id) != kResultTrue {
                return Ok(None);
            }
            let stream = create_memory_stream_with_metadata(None, StreamStateType::TrackPreset);
            self._host_app.register_memory_stream(&stream)?;
            let stream_ptr = stream
                .as_com_ref::<IBStream>()
                .ok_or_else(|| Error::InterfaceError("failed to create IBStream".to_string()))?;
            let result =
                data_interface.getProgramData(program_list_id, program_index, stream_ptr.as_ptr());
            if result == kResultOk {
                Ok(Some(stream.to_vec()))
            } else {
                Err(Error::Other(format!(
                    "IProgramListData::getProgramData failed: {result:#x}"
                )))
            }
        }
    }

    fn set_program_data(
        &mut self,
        program_list_id: i32,
        program_index: i32,
        data: &[u8],
    ) -> Result<()> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::ProgramListData)?;
        if program_index < 0 {
            return Err(Error::InvalidParameter(format!(
                "program index must be non-negative, got {program_index}"
            )));
        }
        self.ensure_stream_size(data)?;
        self.ensure_control_thread("program data restore")?;
        let data_interface = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IProgramListData>())
            .ok_or_else(|| {
                Error::Other("plugin does not implement IProgramListData".to_string())
            })?;
        unsafe {
            if data_interface.programDataSupported(program_list_id) != kResultTrue {
                return Err(Error::Other(format!(
                    "plugin does not support data for program list {program_list_id}"
                )));
            }
            let stream = create_memory_stream_from_with_metadata(
                data.to_vec(),
                None,
                StreamStateType::TrackPreset,
            );
            self._host_app.register_memory_stream(&stream)?;
            let stream_ptr = stream
                .as_com_ref::<IBStream>()
                .ok_or_else(|| Error::InterfaceError("failed to create IBStream".to_string()))?;
            let result =
                data_interface.setProgramData(program_list_id, program_index, stream_ptr.as_ptr());
            if result == kResultOk {
                *self
                    .unit_cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = None;
                self.refresh_program_change_cache();
                Ok(())
            } else {
                Err(Error::Other(format!(
                    "IProgramListData::setProgramData failed: {result:#x}"
                )))
            }
        }
    }

    fn get_unit_data(&self, unit_id: i32) -> Result<Option<Vec<u8>>> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitData)?;
        self.ensure_control_thread("unit data read")?;
        let Some(data_interface) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IUnitData>())
        else {
            return Ok(None);
        };
        unsafe {
            if data_interface.unitDataSupported(unit_id) != kResultTrue {
                return Ok(None);
            }
            let stream = create_memory_stream_with_metadata(None, StreamStateType::TrackPreset);
            self._host_app.register_memory_stream(&stream)?;
            let stream_ptr = stream
                .as_com_ref::<IBStream>()
                .ok_or_else(|| Error::InterfaceError("failed to create IBStream".to_string()))?;
            let result = data_interface.getUnitData(unit_id, stream_ptr.as_ptr());
            if result == kResultOk {
                Ok(Some(stream.to_vec()))
            } else {
                Err(Error::Other(format!(
                    "IUnitData::getUnitData failed: {result:#x}"
                )))
            }
        }
    }

    fn set_unit_data(&mut self, unit_id: i32, data: &[u8]) -> Result<()> {
        self._host_app
            .require_plugin_interface(crate::PluginInterface::UnitData)?;
        self.ensure_stream_size(data)?;
        self.ensure_control_thread("unit data restore")?;
        let data_interface = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IUnitData>())
            .ok_or_else(|| Error::Other("plugin does not implement IUnitData".to_string()))?;
        unsafe {
            if data_interface.unitDataSupported(unit_id) != kResultTrue {
                return Err(Error::Other(format!(
                    "plugin does not support data for unit {unit_id}"
                )));
            }
            let stream = create_memory_stream_from_with_metadata(
                data.to_vec(),
                None,
                StreamStateType::TrackPreset,
            );
            self._host_app.register_memory_stream(&stream)?;
            let stream_ptr = stream
                .as_com_ref::<IBStream>()
                .ok_or_else(|| Error::InterfaceError("failed to create IBStream".to_string()))?;
            let result = data_interface.setUnitData(unit_id, stream_ptr.as_ptr());
            if result == kResultOk {
                *self
                    .unit_cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = None;
                self.refresh_program_change_cache();
                Ok(())
            } else {
                Err(Error::Other(format!(
                    "IUnitData::setUnitData failed: {result:#x}"
                )))
            }
        }
    }

    fn begin_host_edit(&mut self, parameter_id: u32) -> Result<()> {
        self.ensure_control_thread("host edit begin")?;
        let editing = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IEditControllerHostEditing>())
            .ok_or_else(|| {
                Error::Other("plugin does not implement IEditControllerHostEditing".to_string())
            })?;
        Self::check_controller_result(
            unsafe { editing.beginEditFromHost(parameter_id) },
            "IEditControllerHostEditing::beginEditFromHost",
        )
    }

    fn end_host_edit(&mut self, parameter_id: u32) -> Result<()> {
        self.ensure_control_thread("host edit end")?;
        let editing = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IEditControllerHostEditing>())
            .ok_or_else(|| {
                Error::Other("plugin does not implement IEditControllerHostEditing".to_string())
            })?;
        Self::check_controller_result(
            unsafe { editing.endEditFromHost(parameter_id) },
            "IEditControllerHostEditing::endEditFromHost",
        )
    }

    fn send_midi_learn(&mut self, bus: i32, channel: i16, controller: u16) -> Result<()> {
        if bus < 0 || !(0..16).contains(&i32::from(channel)) || controller > 129 {
            return Err(Error::InvalidParameter(format!(
                "invalid live MIDI controller address ({bus}, {channel}, {controller})"
            )));
        }
        self.ensure_control_thread("MIDI learn notification")?;
        let midi_learn = self
            .controller
            .as_ref()
            .and_then(|edit_controller| edit_controller.cast::<IMidiLearn>())
            .ok_or_else(|| Error::Other("plugin does not implement IMidiLearn".to_string()))?;
        Self::check_controller_result(
            unsafe { midi_learn.onLiveMIDIControllerInput(bus, channel, controller as i16) },
            "IMidiLearn::onLiveMIDIControllerInput",
        )
    }

    fn set_automation_state(&mut self, state: crate::plugin::AutomationState) -> Result<()> {
        use crate::plugin::AutomationState;
        self.ensure_control_thread("automation state update")?;
        let automation = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IAutomationState>())
            .ok_or_else(|| {
                Error::Other("plugin does not implement IAutomationState".to_string())
            })?;
        let state = match state {
            AutomationState::Off => IAutomationState_::AutomationStates_::kNoAutomation,
            AutomationState::Read => IAutomationState_::AutomationStates_::kReadState,
            AutomationState::Write => IAutomationState_::AutomationStates_::kWriteState,
            AutomationState::ReadWrite => IAutomationState_::AutomationStates_::kReadWriteState,
        };
        Self::check_controller_result(
            unsafe { automation.setAutomationState(state) },
            "IAutomationState::setAutomationState",
        )
    }

    fn remap_parameter_id(&self, old_plugin_uid: &str, old_param_id: u32) -> Result<Option<u32>> {
        let old_uid = crate::internal::utils::parse_class_uid(old_plugin_uid).ok_or_else(|| {
            Error::InvalidParameter(
                "plugin UID must contain exactly 32 hexadecimal characters".to_string(),
            )
        })?;
        self.ensure_control_thread("parameter id remapping")?;
        let Some(remapper) = self
            .controller
            .as_ref()
            .and_then(|controller| controller.cast::<IRemapParamID>())
        else {
            return Ok(None);
        };

        let mut new_param_id = 0;
        let result = unsafe {
            remapper.getCompatibleParamID(&old_uid as *const TUID, old_param_id, &mut new_param_id)
        };
        if result == kResultOk || result == kResultTrue {
            Ok(Some(new_param_id))
        } else if result == kResultFalse || result == kNotImplemented || result == kNoInterface {
            Ok(None)
        } else {
            Err(Error::InterfaceError(format!(
                "IRemapParamID::getCompatibleParamID failed: {result:#x}"
            )))
        }
    }

    fn midi_panic(&mut self) -> Result<()> {
        // Release per-voice notes with their exact ids first.
        for &(note_id, channel, pitch) in self.active_notes.iter() {
            unsafe {
                let mut event: Event = std::mem::zeroed();
                event.busIndex = 0;
                event.sampleOffset = 0;
                event.flags = Event_::EventFlags_::kIsLive as u16;
                event.r#type = kNoteOffEvent as u16;
                event.__field0.noteOff.noteId = note_id;
                event.__field0.noteOff.channel = channel;
                event.__field0.noteOff.pitch = pitch;
                self.input_events.add_raw_event(&event);
            }
        }
        self.active_notes.clear();

        // Ordinary MIDI events use noteId -1, so release every channel/pitch that is active.
        for index in 0..self.ordinary_note_counts.len() {
            if self.ordinary_note_counts[index] == 0 {
                continue;
            }
            let channel = (index / 128) as i16;
            let pitch = (index % 128) as i16;
            unsafe {
                let mut event: Event = std::mem::zeroed();
                event.busIndex = 0;
                event.sampleOffset = 0;
                event.flags = Event_::EventFlags_::kIsLive as u16;
                event.r#type = kNoteOffEvent as u16;
                event.__field0.noteOff.noteId = -1;
                event.__field0.noteOff.channel = channel;
                event.__field0.noteOff.pitch = pitch;
                self.input_events.add_raw_event(&event);
            }
            self.ordinary_note_counts[index] = 0;
        }

        // Core tracked NoteOff does not depend on optional mapping. Only the
        // best-effort panic CC extension is omitted when it is undeclared.
        if !self
            ._host_app
            .consumes_plugin_interface(crate::PluginInterface::MidiMapping)
        {
            return Ok(());
        }
        // Also route the standard panic controllers through IMidiMapping for plugins that
        // explicitly expose them as parameters. Never place legacy-MIDI-out events on input.
        for channel in 0..MIDI_CHANNEL_COUNT {
            let Some(channel) = MidiChannel::from_index(channel as u8) else {
                continue;
            };
            for controller in [123u16, 120, 121] {
                self.queue_mapped_midi_controller(channel, controller, 0.0, 0)?;
            }
        }
        Ok(())
    }

    fn output_channel_count(&self) -> usize {
        unsafe {
            let bus_count = self
                .component
                .getBusCount(sdk_enum_i32(kAudio), sdk_enum_i32(kOutput));
            let mut total = 0usize;
            for i in 0..bus_count {
                if !self
                    .bus_activation
                    .audio_outputs
                    .get(i as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                let mut info: BusInfo = std::mem::zeroed();
                if self.component.getBusInfo(
                    sdk_enum_i32(kAudio),
                    sdk_enum_i32(kOutput),
                    i,
                    &mut info,
                ) == kResultOk
                {
                    total += info.channelCount.max(0) as usize;
                } else {
                    let mut arrangement = 0u64;
                    if self
                        .processor
                        .getBusArrangement(sdk_enum_i32(kOutput), i, &mut arrangement)
                        == kResultOk
                    {
                        total += arrangement.count_ones() as usize;
                    }
                }
            }
            total
        }
    }

    fn deactivate_configuration_stopped(
        &mut self,
    ) -> std::result::Result<(), crate::configuration_capture::ConfigurationCaptureError> {
        use crate::configuration_capture::{
            ConfigurationCaptureError as CaptureError, ConfigurationLifecyclePhase as Phase,
        };
        if thread::current().id() != self.control_thread {
            return Err(CaptureError::WrongThread);
        }
        if self
            .pending_processor_parameter_input()
            .map_err(|_| CaptureError::PoisonedBuffer)?
        {
            return Err(CaptureError::PendingParameterDelivery);
        }
        // Device, sample format, block size and process mode belong to the
        // prepared processing contract.
        if self.applied_setup != Some(self.current_setup()) {
            return Err(CaptureError::ChangedSetup);
        }
        if self.is_processing {
            let result = unsafe { self.processor.setProcessing(0) };
            if result != kResultOk && result != kNotImplemented {
                return Err(CaptureError::LifecycleFailure {
                    phase: Phase::StopProcessing,
                    result,
                });
            }
            self.is_processing = false;
        }
        if self.is_active {
            let result = self.set_component_active(false);
            if result != kResultOk {
                return Err(CaptureError::LifecycleFailure {
                    phase: Phase::Deactivate,
                    result,
                });
            }
            self.is_active = false;
        }
        Ok(())
    }

    fn activate_configuration_stopped(
        &mut self,
    ) -> std::result::Result<(), crate::configuration_capture::ConfigurationCaptureError> {
        use crate::configuration_capture::{
            ConfigurationCaptureError as CaptureError, ConfigurationLifecyclePhase as Phase,
        };
        if thread::current().id() != self.control_thread {
            return Err(CaptureError::WrongThread);
        }
        if self.is_processing {
            return Err(CaptureError::StillProcessing);
        }
        if self.is_active || self.applied_setup != Some(self.current_setup()) {
            return Err(CaptureError::ChangedSetup);
        }
        let result = self.set_component_active(true);
        if result != kResultOk {
            return Err(CaptureError::LifecycleFailure {
                phase: Phase::Activate,
                result,
            });
        }
        self.is_active = true;
        // Old note state is no longer an admitted continuation of this component.
        self.active_notes.clear();
        Ok(())
    }

    fn confirm_retained_bus_arrangements(
        &mut self,
        inputs: &[crate::audio::SpeakerArrangement],
        outputs: &[crate::audio::SpeakerArrangement],
    ) -> Result<()> {
        use crate::audio::MAX_OBSERVED_AUDIO_BUSES as MAX_BUSES;
        self.ensure_control_thread("retained audio bus negotiation")?;
        if self.is_active || self.is_processing || self.applied_setup != Some(self.current_setup())
        {
            return Err(Error::Other(
                "retained audio bus negotiation requires an inactive setup".into(),
            ));
        }
        let data = self
            .process_data
            .as_ref()
            .ok_or_else(|| Error::Other("Process data not initialized".into()))?;
        let mut input_masks = [0; MAX_BUSES];
        let mut output_masks = [0; MAX_BUSES];
        for (arrangements, buffers, masks) in [
            (inputs, data.input_bus_buffers.as_slice(), &mut input_masks),
            (
                outputs,
                data.output_bus_buffers.as_slice(),
                &mut output_masks,
            ),
        ] {
            if arrangements.len() > MAX_BUSES
                || arrangements.len() != buffers.len()
                || arrangements
                    .iter()
                    .zip(buffers)
                    .any(|(row, bus)| i32::try_from(row.channel_count()) != Ok(bus.numChannels))
            {
                return Err(Error::InvalidParameter(
                    "speaker arrangements exceed the retained process buffer geometry".into(),
                ));
            }
            for (mask, row) in masks.iter_mut().zip(arrangements) {
                *mask = row.raw();
            }
        }
        // SAFETY: the component is inactive on its owner thread. Both fixed
        // arrays cover the checked counts for the duration of the call.
        let result = unsafe {
            self.processor.setBusArrangements(
                input_masks.as_mut_ptr(),
                inputs.len() as i32,
                output_masks.as_mut_ptr(),
                outputs.len() as i32,
            )
        };
        if result != kResultOk && result != kResultFalse {
            return Err(Error::InterfaceError(format!(
                "retained setBusArrangements failed: {result:#x}"
            )));
        }
        Ok(())
    }

    fn replace_stopped_audio_buffers(
        &mut self,
        caller: &mut BusAudioBuffers,
        inputs: &[crate::audio::SpeakerArrangement],
        outputs: &[crate::audio::SpeakerArrangement],
        replacement_grant: usize,
    ) -> Result<usize> {
        use crate::audio::processing_resources::{caller_buffers, vector};
        use crate::audio::ProcessingResourceBounds;
        use crate::audio::{AudioBusObservationError, AudioBusQueryFrame};
        use crate::error::ProcessingResourceError as Refusal;

        self.ensure_control_thread("retained audio buffer replacement")?;
        if self.is_active || self.is_processing || self.applied_setup != Some(self.current_setup())
        {
            return Err(Error::Other(
                "retained audio buffer replacement requires an inactive setup".into(),
            ));
        }
        let bounds = self
            .processing_resource_bounds
            .ok_or(Error::ProcessingResources(Refusal::UnsupportedBackend))?;
        let required = bounds.stopped_audio_replacement_bytes(inputs, outputs, self.block_size)?;
        if required > replacement_grant {
            return Err(Error::ProcessingResources(Refusal::ReplacementGrant));
        }
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        validate_process_bus_buffers(&self.process_data, &self.bus_activation, caller)?;

        let mut frame = AudioBusQueryFrame::default();
        let live =
            self.observe_audio_buses_bounded(&mut frame, None)
                .map_err(|stage| match stage {
                    AudioBusObservationError::Metadata(error)
                    | AudioBusObservationError::Layout(error)
                    | AudioBusObservationError::Arrangements(error) => error,
                })?;
        for (approved, native, retained, actual) in [
            (
                inputs,
                live.native_inputs,
                live.layout_inputs,
                live.input_arrangements,
            ),
            (
                outputs,
                live.native_outputs,
                live.layout_outputs,
                live.output_arrangements,
            ),
        ] {
            if approved != actual
                || approved.len() != native.len()
                || approved.len() != retained.len()
                || approved
                    .iter()
                    .zip(native)
                    .any(|(mask, row)| mask.channel_count() != row.channel_count)
            {
                return Err(Error::InvalidParameter(
                    "current native audio buses differ from the approved retained indices or masks"
                        .into(),
                ));
            }
        }

        let data = self
            .process_data
            .as_mut()
            .ok_or_else(|| Error::Other("Process data not initialized".into()))?;
        // The direction-local slots and their activation ACKs remain owned by
        // this instance. Only the PCM geometry of those slots changes here.
        let input_layout = &mut frame.layout_inputs[..inputs.len()];
        let output_layout = &mut frame.layout_outputs[..outputs.len()];
        let descriptors = |layout: &mut [AudioBusConfig],
                           masks: &[crate::audio::SpeakerArrangement]| {
            let mut rows = vector(layout.len())?;
            for (bus, mask) in layout.iter_mut().zip(masks) {
                bus.channel_count = mask.channel_count();
                // SAFETY: AudioBusBuffers is SDK POD with a nullable pointer union.
                let mut row: AudioBusBuffers = unsafe { std::mem::zeroed() };
                row.numChannels = bus.channel_count as i32;
                rows.push(row);
            }
            Ok::<_, Error>(rows)
        };
        let input_rows = descriptors(input_layout, inputs)?;
        let output_rows = descriptors(output_layout, outputs)?;
        let samples = match self.sample_size {
            ProcessingSampleSize::F32 => {
                HostSampleBuffers::F32(build_typed_sample_buffers_bounded(
                    bounds,
                    self.block_size,
                    &input_rows,
                    &self.bus_activation.audio_inputs,
                    &output_rows,
                    &self.bus_activation.audio_outputs,
                )?)
            }
            ProcessingSampleSize::F64 => {
                HostSampleBuffers::F64(build_typed_sample_buffers_bounded(
                    bounds,
                    self.block_size,
                    &input_rows,
                    &self.bus_activation.audio_inputs,
                    &output_rows,
                    &self.bus_activation.audio_outputs,
                )?)
            }
        };
        // Capacity is exact because every nested owner used the checked vector builder.
        let bytes = match self.sample_size {
            ProcessingSampleSize::F32 => ProcessingResourceBounds::replaced_audio_bytes::<f32>(
                input_layout,
                output_layout,
                self.block_size,
            )?,
            ProcessingSampleSize::F64 => ProcessingResourceBounds::replaced_audio_bytes::<f64>(
                input_layout,
                output_layout,
                self.block_size,
            )?,
        };
        let new_caller = caller_buffers(
            bounds,
            input_layout,
            output_layout,
            self.block_size,
            self.sample_rate,
        )?;

        // No native call or fallible work after publishing the new pointers.
        // Reuse the stable ProcessData owner, context, events and parameter queues.
        data.input_bus_buffers = input_rows;
        data.output_bus_buffers = output_rows;
        data.sample_buffers = samples;
        data.bind_audio_io();
        *caller = new_caller;
        Ok(bytes)
    }

    fn save_state_bounded(
        &mut self,
        state_limit: usize,
        buffer_grant: usize,
    ) -> std::result::Result<
        crate::configuration_capture::BoundedConfigurationState,
        crate::configuration_capture::ConfigurationCaptureError,
    > {
        use crate::configuration_capture::ConfigurationCaptureError as CaptureError;
        if thread::current().id() != self.control_thread {
            return Err(CaptureError::WrongThread);
        }
        if self.is_processing {
            return Err(CaptureError::StillProcessing);
        }
        self.capture_native_state_bounded(state_limit, buffer_grant)
    }

    fn capture_author_state_bounded(
        &mut self,
        state_limit: usize,
        buffer_grant: usize,
    ) -> std::result::Result<
        crate::configuration_capture::BoundedConfigurationState,
        crate::configuration_capture::ConfigurationCaptureError,
    > {
        // Full &mut PluginImpl is unavailable while scoped DSP fields are borrowed.
        // getState is a main-thread authored configuration read, not a checkpoint.
        self.capture_native_state_bounded(state_limit, buffer_grant)
    }

    fn save_state(&self) -> Result<Vec<u8>> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }

        self.drain_deferred_controller_sync();
        self.ensure_controller_parameters_ready()?;
        unsafe {
            let component_stream =
                create_memory_stream_with_metadata(None, StreamStateType::Project);
            self._host_app.register_memory_stream(&component_stream)?;
            let component_ptr = component_stream.to_com_ptr::<IBStream>().ok_or_else(|| {
                Error::InterfaceError("Failed to create component state stream".into())
            })?;
            let result = self.component.getState(component_ptr.as_ptr());
            if result != kResultOk {
                return Err(Error::Other(format!(
                    "Plugin does not provide state (getState: {result:#x})"
                )));
            }

            // A single-component plugin's "controller" is the component itself, so asking it for
            // its state returns the blob above a second time: the envelope would carry the same
            // bytes twice, the combined size cap would effectively halve, and `load_state` would
            // apply `setState` twice. `load_state` has the matching guard.
            let controller = if let Some(controller) =
                self.controller.as_ref().filter(|_| !self.single_component)
            {
                let stream = create_memory_stream_with_metadata(None, StreamStateType::Project);
                self._host_app.register_memory_stream(&stream)?;
                let stream_ptr = stream.to_com_ptr::<IBStream>().ok_or_else(|| {
                    Error::InterfaceError("Failed to create controller state stream".into())
                })?;
                let result = controller.getState(stream_ptr.as_ptr());
                if result == kResultOk {
                    Some(stream.to_vec())
                } else if result == kNotImplemented || result == kResultFalse {
                    None
                } else {
                    return Err(Error::Other(format!(
                        "Failed to save controller state (getState: {result:#x})"
                    )));
                }
            } else {
                None
            };

            self.ensure_controller_parameters_ready()?;
            encode_state_snapshot(&StateSnapshot {
                component: component_stream.to_vec(),
                controller,
            })
        }
    }

    fn load_state_with_context(&mut self, data: &[u8], context: &StateContext) -> Result<()> {
        if self.pending_processor_parameter_input()? {
            return Err(Error::PendingParameterDelivery);
        }
        self.ensure_controller_parameters_ready()?;

        let snapshot = decode_state_snapshot(data)?;
        self.bus_activation.event_readiness = None;
        let was_processing = self.is_processing;
        let was_active = self.is_active;

        unsafe {
            if was_processing {
                let result = self.processor.setProcessing(0);
                if result != kResultOk && result != kNotImplemented {
                    return Err(Error::Other(format!(
                        "Failed to stop processing before state restore: {result:#x}"
                    )));
                }
                self.is_processing = false;
            }
            if was_active {
                let result = self.set_component_active(false);
                if result != kResultOk {
                    if was_processing {
                        let resumed = self.processor.setProcessing(1);
                        self.is_processing = resumed == kResultOk || resumed == kNotImplemented;
                    }
                    return Err(Error::Other(format!(
                        "Failed to deactivate component before state restore: {result:#x}"
                    )));
                }
                self.is_active = false;
            }

            let apply_result = (|| -> Result<()> {
                let comp_stream = create_state_restore_stream(snapshot.component.clone(), context);
                self._host_app.register_memory_stream(&comp_stream)?;
                let comp_ptr = comp_stream.to_com_ptr::<IBStream>().ok_or_else(|| {
                    Error::InterfaceError("Failed to create component state stream".into())
                })?;
                let result = self.component.setState(comp_ptr.as_ptr());
                if result != kResultOk && result != kNotImplemented {
                    return Err(Error::Other(format!(
                        "Failed to restore component state (setState: {result:#x})"
                    )));
                }

                if !self.single_component {
                    if let Some(controller) = self.controller.as_ref() {
                        let stream =
                            create_state_restore_stream(snapshot.component.clone(), context);
                        self._host_app.register_memory_stream(&stream)?;
                        let stream_ptr = stream.to_com_ptr::<IBStream>().ok_or_else(|| {
                            Error::InterfaceError(
                                "Failed to create controller component-state stream".into(),
                            )
                        })?;
                        let result = controller.setComponentState(stream_ptr.as_ptr());
                        if result != kResultOk && result != kNotImplemented {
                            return Err(Error::Other(format!(
                                "Failed to sync component state to controller \
                                 (setComponentState: {result:#x})"
                            )));
                        }
                    }
                }

                if let (Some(controller), Some(controller_state)) =
                    (self.controller.as_ref(), snapshot.controller.as_ref())
                {
                    let stream = create_state_restore_stream(controller_state.clone(), context);
                    self._host_app.register_memory_stream(&stream)?;
                    let stream_ptr = stream.to_com_ptr::<IBStream>().ok_or_else(|| {
                        Error::InterfaceError("Failed to create controller state stream".into())
                    })?;
                    let result = controller.setState(stream_ptr.as_ptr());
                    if result != kResultOk && result != kNotImplemented {
                        return Err(Error::Other(format!(
                            "Failed to restore controller state (setState: {result:#x})"
                        )));
                    }
                }

                self.pending_param_changes.clear();
                if let Some(process_data) = self.process_data.as_ref() {
                    process_data.input_param_changes.clear_all();
                }
                *self
                    .unit_cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = None;
                self.refresh_midi_mapping_cache();
                self.refresh_program_change_cache();
                Ok(())
            })();

            if self.load_preparation == crate::host::PluginLoadPreparation::Deferred
                && self.process_data.is_none()
            {
                return apply_result;
            }

            let restore_result = (|| -> Result<()> {
                // setState can change audio buses even at an unchanged rate/block size.
                // Reconcile and rebuild while inactive, including after a failed native
                // apply that may already have changed the component. Never resume after
                // preparation failure; keep the original apply error primary below.
                self.setup_processing()?;
                if was_active {
                    self.activate()?;
                }
                if was_processing {
                    let event_readiness = if apply_result.is_ok() {
                        Some(self.checked_event_readiness())
                    } else {
                        None
                    };
                    let result = self.processor.setProcessing(1);
                    if result != kResultOk && result != kNotImplemented {
                        return Err(Error::Other(format!(
                            "Failed to resume processing after state restore: {result:#x}"
                        )));
                    }
                    self.is_processing = true;
                    self.bus_activation.event_readiness = event_readiness;
                }
                Ok(())
            })();

            match (apply_result, restore_result) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(apply), Ok(())) => Err(apply),
                (Ok(()), Err(restore)) => Err(restore),
                (Err(apply), Err(restore)) => Err(Error::Other(format!(
                    "{apply}; additionally failed to restore plugin lifecycle: {restore}"
                ))),
            }
        }
    }
}

/// Convert a raw VST3 `Event` (as a plugin emits into its output event list) into a safe
/// [`MidiEvent`]. Returns `None` for event types this library doesn't model.
#[cfg(test)]
#[allow(non_upper_case_globals)]
// kNoteOnEvent etc. are VST3 SDK constants
// SDK enum constants (event types, controller numbers) are generated as `i32` on some
// targets (Windows) and `u32` on others (macOS); the `u8` field casts are likewise needed
// where `c_char` is `i8`. We match the `u32` scrutinee against `<const> as u32` and allow
// the cast clippy flags as redundant on the targets where it already matches.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn event_to_midi(e: &Event) -> Option<MidiEvent> {
    unsafe {
        match e.r#type as u32 {
            t if t == kNoteOnEvent as u32 => {
                let n = &e.__field0.noteOn;
                Some(MidiEvent::NoteOn {
                    channel: MidiChannel::from_index(n.channel as u8)?,
                    note: (n.pitch.clamp(0, 127)) as u8,
                    velocity: (n.velocity * 127.0).round().clamp(0.0, 127.0) as u8,
                })
            }
            t if t == kNoteOffEvent as u32 => {
                let n = &e.__field0.noteOff;
                Some(MidiEvent::NoteOff {
                    channel: MidiChannel::from_index(n.channel as u8)?,
                    note: (n.pitch.clamp(0, 127)) as u8,
                    velocity: (n.velocity * 127.0).round().clamp(0.0, 127.0) as u8,
                })
            }
            t if t == kPolyPressureEvent as u32 => {
                let p = &e.__field0.polyPressure;
                Some(MidiEvent::PolyAftertouch {
                    channel: MidiChannel::from_index(p.channel as u8)?,
                    note: (p.pitch.clamp(0, 127)) as u8,
                    pressure: (p.pressure * 127.0).round().clamp(0.0, 127.0) as u8,
                })
            }
            t if t == kLegacyMIDICCOutEvent as u32 => {
                let c = &e.__field0.midiCCOut;
                let channel = MidiChannel::from_index(c.channel as u8)?;
                let value = (c.value as u8) & 0x7F;
                match c.controlNumber as u32 {
                    n if n == ControllerNumbers_::kPitchBend as u32 => Some(MidiEvent::PitchBend {
                        channel,
                        value: (((c.value2 as u16) & 0x7F) << 7) | value as u16,
                    }),
                    n if n == ControllerNumbers_::kAfterTouch as u32 => {
                        Some(MidiEvent::ChannelAftertouch {
                            channel,
                            pressure: value,
                        })
                    }
                    cc if cc < 128 => Some(MidiEvent::ControlChange {
                        channel,
                        controller: cc as u8,
                        value,
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

impl PluginImpl {
    /// Translate a MIDI controller through the prebuilt IMidiMapping table and queue the
    /// resulting processor automation (which also mirrors the value to the controller, so a
    /// plugin's editor follows CC-driven changes). Unmapped controllers are intentionally
    /// ignored: VST3 does not permit legacy controller-out events on the component's input
    /// event list.
    fn queue_mapped_midi_controller(
        &mut self,
        channel: MidiChannel,
        controller: u16,
        normalized: f64,
        sample_offset: i32,
    ) -> Result<()> {
        // Rebuild the table here if a restart invalidated it off-thread; a no-op on the audio
        // thread, which must never make controller calls.
        self._host_app
            .require_plugin_interface(crate::PluginInterface::MidiMapping)?;
        self.service_control_thread_caches();
        if let Some(id) =
            self.checked_midi_cc_to_parameter(0, channel.as_index() as i16, controller)?
        {
            self.queue_processor_parameter_at(id, normalized, sample_offset)?;
        }
        Ok(())
    }

    #[allow(clippy::unnecessary_cast)]
    unsafe fn activate_default_buses(component: &ComPtr<IComponent>) -> Result<BusActivationState> {
        Self::activate_default_buses_with_bounds(component, None)
    }

    unsafe fn activate_default_buses_with_bounds(
        component: &ComPtr<IComponent>,
        bounds: Option<crate::audio::ProcessingResourceBounds>,
    ) -> Result<BusActivationState> {
        let mut total = 0;
        let mut read_and_activate = |media: i32, direction: i32| -> Result<Vec<bool>> {
            let count = component.getBusCount(media, direction);
            let mut states = if let Some(bounds) = bounds {
                crate::audio::processing_resources::vector(bounds.native_buses(count)?)?
            } else {
                Vec::with_capacity(count.max(0) as usize)
            };
            for index in 0..count {
                let mut info: BusInfo = std::mem::zeroed();
                let status = component.getBusInfo(media, direction, index, &mut info);
                if let Some(bounds) = bounds {
                    if status == kResultOk {
                        let channels = info.channelCount.max(0) as usize;
                        bounds.channels(channels)?;
                        total = crate::audio::processing_resources::add(total, channels)?;
                        bounds.total(total)?;
                    }
                }
                let active =
                    status == kResultOk && (info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE) != 0;
                if active {
                    let result = component.activateBus(media, direction, index, 1);
                    if result != kResultOk {
                        return Err(Error::InterfaceError(format!(
                            "activateBus failed for default-active bus \
                             ({media}, {direction}, {index}): {result:#x}"
                        )));
                    }
                }
                states.push(active);
            }
            Ok(states)
        };

        let audio_inputs = read_and_activate(sdk_enum_i32(kAudio), sdk_enum_i32(kInput))?;
        let audio_outputs = read_and_activate(sdk_enum_i32(kAudio), sdk_enum_i32(kOutput))?;
        let (event_inputs, event_outputs) = Self::activate_default_event_buses(component)?;
        Ok(BusActivationState {
            audio_inputs,
            audio_outputs,
            event_inputs,
            event_outputs,
            event_readiness: None,
        })
    }

    unsafe fn activate_default_event_buses(
        component: &ComPtr<IComponent>,
    ) -> Result<(Vec<EventBusActivation>, Vec<EventBusActivation>)> {
        let read_events =
            |direction: crate::audio::BusDirection| -> Result<Vec<EventBusActivation>> {
                let native_direction = event_direction(direction);
                let count = bounded_event_count(
                    direction,
                    component.getBusCount(sdk_enum_i32(kEvent), native_direction),
                )?;
                let mut states = Vec::new();
                states
                    .try_reserve_exact(count)
                    .map_err(|_| Error::NativeEvent(NativeEventError::Allocation))?;
                for index in 0..count {
                    let mut info: BusInfo = std::mem::zeroed();
                    let status = component.getBusInfo(
                        sdk_enum_i32(kEvent),
                        native_direction,
                        index as i32,
                        &mut info,
                    );
                    let (role, channel_count) =
                        checked_event_bus_info(direction, index as i32, status, &info)?;
                    let active = info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE != 0;
                    if active {
                        let status = component.activateBus(
                            sdk_enum_i32(kEvent),
                            native_direction,
                            index as i32,
                            1,
                        );
                        if status != kResultOk {
                            return Err(Error::NativeEvent(NativeEventError::BusMetadata {
                                direction,
                                index: index as i32,
                                result: status,
                            }));
                        }
                    }
                    states.push(EventBusActivation {
                        role,
                        channel_count,
                        active,
                    });
                }
                Ok(states)
            };
        Ok((
            read_events(crate::audio::BusDirection::Input)?,
            read_events(crate::audio::BusDirection::Output)?,
        ))
    }

    /// Get or create controller (handles both single-component and separate controller)
    unsafe fn get_or_create_controller(
        component: &ComPtr<IComponent>,
        factory: &ComPtr<IPluginFactory>,
        context: *mut FUnknown,
    ) -> Result<Option<ComPtr<IEditController>>> {
        // First, try to cast component to IEditController (single component)
        if let Some(controller) = component.cast::<IEditController>() {
            log::debug!("Component implements IEditController (single component)");
            return Ok(Some(controller));
        }

        // If not single component, try to get separate controller
        log::debug!("Component is separate from controller, getting controller class ID...");
        let mut controller_cid: [std::os::raw::c_char; 16] = [0; 16];
        let result = component.getControllerClassId(&mut controller_cid);

        if result != kResultOk {
            log::warn!("Failed to get controller class ID: {:#x}", result);
            return Ok(None);
        }

        log::debug!("Got controller class ID, creating controller...");
        let mut controller_ptr: *mut IEditController = ptr::null_mut();
        let create_result = factory.createInstance(
            controller_cid.as_ptr(),
            IEditController::IID.as_ptr() as *const std::os::raw::c_char,
            &mut controller_ptr as *mut _ as *mut _,
        );

        if create_result != kResultOk || controller_ptr.is_null() {
            log::warn!(
                "Failed to create controller: {:#x}, ptr is null: {}",
                create_result,
                controller_ptr.is_null()
            );
            return Ok(None);
        }

        let controller = ComPtr::<IEditController>::from_raw(controller_ptr)
            .ok_or_else(|| Error::InterfaceError("Failed to wrap controller".to_string()))?;

        // Initialize controller with the same host context as the component.
        log::debug!("Initializing controller...");
        let init_result = controller.initialize(context);
        if init_result != kResultOk {
            log::warn!("Failed to initialize controller: {:#x}", init_result);
            return Ok(None);
        }

        log::debug!("Controller created and initialized successfully");
        Ok(Some(controller))
    }

    /// Connect component and controller via IConnectionPoint
    unsafe fn connect_component_and_controller(
        component: &ComPtr<IComponent>,
        controller: &ComPtr<IEditController>,
    ) -> Result<Option<ConnectionPair>> {
        // Try to get connection points
        let comp_cp = component.cast::<IConnectionPoint>();
        let ctrl_cp = controller.cast::<IConnectionPoint>();

        if let (Some(comp_cp), Some(ctrl_cp)) = (comp_cp, ctrl_cp) {
            let connection = ConnectionPair::connect(comp_cp, ctrl_cp);
            if connection.is_some() {
                log::debug!("Components connected successfully");
            } else {
                log::warn!("Component connection proxy not established (continuing)");
            }
            Ok(connection)
        } else {
            log::debug!("Components do not support IConnectionPoint - might be single component");
            Ok(None) // Not an error - single components don't need connection
        }
    }
}

/// Re-acknowledge this owner's index-scoped audio activation policy after a cold
/// configuration change. New indices use their current native default; removed
/// indices receive no callback. This is host ACK state, not an independent active query.
/// The two local vectors replace the resident inventory only after both sides succeed.
fn reconcile_audio_bus_activation(
    component: &ComPtr<IComponent>,
    activation: &mut BusActivationState,
) -> Result<()> {
    reconcile_audio_bus_activation_with_bounds(component, activation, None)
}

fn reconcile_audio_bus_activation_with_bounds(
    component: &ComPtr<IComponent>,
    activation: &mut BusActivationState,
    bounds: Option<crate::audio::ProcessingResourceBounds>,
) -> Result<()> {
    let side = |direction: i32, retained: &[bool]| -> Result<Vec<bool>> {
        // SAFETY: caller owns the live component and enforces inactive/stopped setup.
        let native_count = unsafe { component.getBusCount(sdk_enum_i32(kAudio), direction) };
        let count = if let Some(bounds) = bounds {
            bounds.native_buses(native_count)?
        } else {
            usize::try_from(native_count)
                .map_err(|_| Error::InterfaceError("negative native audio-bus count".to_string()))?
        };
        let mut states = if bounds.is_some() {
            crate::audio::processing_resources::vector(count)?
        } else {
            Vec::new()
        };
        if bounds.is_none() {
            states.try_reserve_exact(count).map_err(|_| {
                Error::InterfaceError("could not reserve audio-bus activation state".to_string())
            })?;
        }
        for index in 0..native_count {
            let active = if let Some(&active) = retained.get(index as usize) {
                active
            } else {
                // Keep the original default-bus policy for a newly observed index:
                // unreadable BusInfo means inactive. Channel/arrangement validation
                // remains with its existing consumers, including prepare_buffers' fallback.
                let mut info: BusInfo = unsafe { std::mem::zeroed() };
                let status = unsafe {
                    component.getBusInfo(sdk_enum_i32(kAudio), direction, index, &mut info)
                };
                if let Some(bounds) = bounds {
                    if status == kResultOk {
                        bounds.channels(info.channelCount.max(0) as usize)?;
                    }
                }
                status == kResultOk && info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE != 0
            };
            // Both true and false policies need a fresh ACK: restoring state may
            // have changed native activation. Never infer an ACK by resizing.
            let result = unsafe {
                component.activateBus(sdk_enum_i32(kAudio), direction, index, u8::from(active))
            };
            if result != kResultOk {
                return Err(Error::InterfaceError(format!(
                    "activateBus failed while preparing audio bus ({direction}, {index}): {result:#x}"
                )));
            }
            states.push(active);
        }
        Ok(states)
    };
    let inputs = side(sdk_enum_i32(kInput), &activation.audio_inputs)?;
    let outputs = side(sdk_enum_i32(kOutput), &activation.audio_outputs)?;
    activation.audio_inputs = inputs;
    activation.audio_outputs = outputs;
    Ok(())
}

// Both consumers traverse the same live component and retained activation rows.
// `begin` runs only after the native count and retained extent are validated:
// the allocating collector therefore keeps its original reserve-before-get order.
fn walk_native_event_bus_direction<T>(
    component: &ComPtr<IComponent>,
    direction: crate::audio::BusDirection,
    retained: &[EventBusActivation],
    begin: impl FnOnce(usize) -> Result<T>,
    mut row: impl FnMut(
        &mut T,
        usize,
        &BusInfo,
        crate::audio::NativeEventBusRole,
        usize,
        bool,
    ) -> Result<()>,
) -> Result<T> {
    let native_direction = event_direction(direction);
    // SAFETY: same live component; the original caller owns its thread/lifecycle boundary.
    let count = unsafe { component.getBusCount(sdk_enum_i32(kEvent), native_direction) };
    let count = bounded_event_count(direction, count)?;
    if retained.len() != count {
        return Err(Error::NativeEvent(NativeEventError::TopologyChanged {
            direction,
        }));
    }
    let mut context = begin(count)?;
    for (index, retained) in retained.iter().enumerate() {
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        // SAFETY: the validated count bounds this direction-local index; BusInfo
        // is initialized SDK output storage, borrowed only during this callback.
        let status = unsafe {
            component.getBusInfo(
                sdk_enum_i32(kEvent),
                native_direction,
                index as i32,
                &mut info,
            )
        };
        let (role, channel_count) = checked_event_bus_info(direction, index as i32, status, &info)?;
        if role != retained.role || channel_count != retained.channel_count {
            return Err(Error::NativeEvent(NativeEventError::TopologyChanged {
                direction,
            }));
        }
        row(
            &mut context,
            index,
            &info,
            role,
            channel_count,
            retained.active,
        )?;
    }
    Ok(context)
}

fn walk_native_event_bus_constraints(
    component: &ComPtr<IComponent>,
    activation: &BusActivationState,
    visitor: &mut dyn FnMut(
        crate::audio::BusDirection,
        usize,
        crate::audio::NativeEventBusRole,
        usize,
        bool,
        bool,
    ) -> Result<()>,
) -> Result<()> {
    for (direction, retained) in [
        (
            crate::audio::BusDirection::Input,
            activation.event_inputs.as_slice(),
        ),
        (
            crate::audio::BusDirection::Output,
            activation.event_outputs.as_slice(),
        ),
    ] {
        walk_native_event_bus_direction(
            component,
            direction,
            retained,
            |_| Ok(()),
            |_, index, info, role, channel_count, host_active| {
                visitor(
                    direction,
                    index,
                    role,
                    channel_count,
                    info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE != 0,
                    host_active,
                )
            },
        )?;
    }
    Ok(())
}

fn query_note_expressions(
    controller: Option<&ComPtr<IEditController>>,
    handler: Option<&ComWrapper<ComponentHandler>>,
    inputs: &[EventBusActivation],
    bus: i32,
    channel: i16,
) -> Result<Vec<crate::midi::NoteExpressionInfo>> {
    let Some(controller) =
        controller.and_then(|controller| controller.cast::<INoteExpressionController>())
    else {
        return Ok(Vec::new());
    };
    let event_bus = usize::try_from(bus)
        .ok()
        .and_then(|index| inputs.get(index))
        .ok_or(Error::NativeEvent(NativeEventError::BusIndex {
            direction: crate::audio::BusDirection::Input,
            index: bus,
            count: inputs.len(),
        }))?;
    if !usize::try_from(channel).is_ok_and(|index| index < event_bus.channel_count) {
        return Err(Error::Other(format!(
            "invalid Note Expression channel {channel} on event input bus {bus}"
        )));
    }
    let revision = || handler.map(|handler| handler.note_expression_revision());
    let begin = revision();
    let expressions = read_note_expressions(&controller, bus, channel)?;
    if revision() != begin {
        return Err(Error::Other(
            "VST3 Note Expression declarations changed during the query".into(),
        ));
    }
    Ok(expressions)
}

fn read_note_expressions(
    controller: &ComPtr<INoteExpressionController>,
    bus: i32,
    channel: i16,
) -> Result<Vec<crate::midi::NoteExpressionInfo>> {
    use crate::midi::{
        validate_note_expression_rows, NoteExpressionInfo, NoteExpressionType,
        MAX_NOTE_EXPRESSIONS_PER_CHANNEL,
    };
    use NoteExpressionTypeInfo_::NoteExpressionTypeFlags_ as Flags;

    // The caller owns the connected controller and runs on its control thread.
    let count = unsafe { controller.getNoteExpressionCount(bus, channel) };
    let capacity = usize::try_from(count)
        .ok()
        .filter(|&count| count <= MAX_NOTE_EXPRESSIONS_PER_CHANNEL)
        .ok_or_else(|| Error::Other(format!("invalid Note Expression count {count}")))?;
    let mut expressions = Vec::new();
    expressions
        .try_reserve_exact(capacity)
        .map_err(|_| Error::NativeEvent(NativeEventError::Allocation))?;
    for index in 0..count {
        // SDK output contains only integers, floats, and fixed UTF-16 arrays.
        let mut info: NoteExpressionTypeInfo = unsafe { std::mem::zeroed() };
        let result = unsafe { controller.getNoteExpressionInfo(bus, channel, index, &mut info) };
        if result != kResultOk {
            return Err(Error::Other(format!(
                "could not read Note Expression {index} on bus {bus}, channel {channel}: {result}"
            )));
        }
        expressions.push(NoteExpressionInfo {
            kind: NoteExpressionType::from_type_id(info.typeId),
            title: crate::internal::utils::vst_string_to_string(&info.title),
            short_title: crate::internal::utils::vst_string_to_string(&info.shortTitle),
            units: crate::internal::utils::vst_string_to_string(&info.units),
            default_value: info.valueDesc.defaultValue,
            min: info.valueDesc.minimum,
            max: info.valueDesc.maximum,
            step_count: info.valueDesc.stepCount,
            is_bipolar: info.flags & sdk_enum_i32(Flags::kIsBipolar) != 0,
            is_one_shot: info.flags & sdk_enum_i32(Flags::kIsOneShot) != 0,
            is_absolute: info.flags & sdk_enum_i32(Flags::kIsAbsolute) != 0,
        });
    }
    validate_note_expression_rows(&expressions)?;
    Ok(expressions)
}

fn census_native_event_buses(
    component: &ComPtr<IComponent>,
    activation: &BusActivationState,
) -> Result<crate::audio::NativeEventBusInfoSet> {
    let side = |direction, retained: &[EventBusActivation]| {
        walk_native_event_bus_direction(
            component,
            direction,
            retained,
            |count| {
                let mut result = Vec::<crate::audio::NativeEventBusInfo>::new();
                result
                    .try_reserve_exact(count)
                    .map_err(|_| Error::NativeEvent(NativeEventError::Allocation))?;
                Ok(result)
            },
            |result, _, info, role, channel_count, host_active| {
                result.push(crate::audio::NativeEventBusInfo {
                    role,
                    name: crate::internal::utils::vst_string_to_string(&info.name),
                    channel_count,
                    default_active: info.flags & sdk_flag_bits::DEFAULT_BUS_ACTIVE != 0,
                    host_active,
                });
                Ok(())
            },
        )
    };
    Ok(crate::audio::NativeEventBusInfoSet {
        inputs: side(crate::audio::BusDirection::Input, &activation.event_inputs)?,
        outputs: side(
            crate::audio::BusDirection::Output,
            &activation.event_outputs,
        )?,
    })
}

fn set_native_component_active(
    component: &ComPtr<IComponent>,
    host: &HostApplication,
    active: bool,
) -> tresult {
    if !active {
        host.flush_data_exchange();
        host.set_data_exchange_active(false);
    }
    // SAFETY: same owner's live component; caller enforces the cold thread/lifecycle boundary.
    let result = unsafe { component.setActive(u8::from(active)) };
    if result == kResultOk || result == kResultTrue {
        host.set_data_exchange_active(active);
    } else if !active {
        host.set_data_exchange_active(true);
    }
    result
}

fn activate_checked_event_bus(
    component: &ComPtr<IComponent>,
    host: &HostApplication,
    activation: &mut BusActivationState,
    is_active: &mut bool,
    direction: crate::audio::BusDirection,
    index: i32,
    active: bool,
) -> Result<()> {
    // A setter attempt invalidates this capability; the census API itself is pure.
    activation.event_readiness = None;
    walk_native_event_bus_constraints(component, activation, &mut |_, _, _, _, _, _| Ok(()))?;
    let states = match direction {
        crate::audio::BusDirection::Input => &mut activation.event_inputs,
        crate::audio::BusDirection::Output => &mut activation.event_outputs,
    };
    // This is the SAME count matched by the complete census, not a second
    // untrusted getBusCount which could widen the accepted index afterwards.
    let count = states.len();
    let state = usize::try_from(index)
        .ok()
        .and_then(|index| states.get_mut(index))
        .ok_or(Error::NativeEvent(NativeEventError::BusIndex {
            direction,
            index,
            count,
        }))?;
    let was_active = *is_active;
    if was_active {
        let result = set_native_component_active(component, host, false);
        if result != kResultOk {
            return Err(Error::NativeEvent(NativeEventError::ComponentActivation {
                active: false,
                result,
            }));
        }
        *is_active = false;
    }
    // SAFETY: index is bounded by the validated same-owner topology; component is inactive.
    let result = unsafe {
        component.activateBus(
            sdk_enum_i32(kEvent),
            event_direction(direction),
            index,
            u8::from(active),
        )
    };
    let operation = if result == kResultOk {
        state.active = active;
        Ok(())
    } else {
        Err(Error::NativeEvent(NativeEventError::BusActivation {
            direction,
            index,
            result,
        }))
    };
    let resume = if was_active {
        let result = set_native_component_active(component, host, true);
        if result == kResultOk {
            *is_active = true;
            Ok(())
        } else {
            Err(Error::NativeEvent(NativeEventError::ComponentActivation {
                active: true,
                result,
            }))
        }
    } else {
        Ok(())
    };
    // Preserve the first operation failure even if lifecycle restoration also failed.
    operation.and(resume)
}

fn event_direction(direction: crate::audio::BusDirection) -> i32 {
    match direction {
        crate::audio::BusDirection::Input => sdk_enum_i32(kInput),
        crate::audio::BusDirection::Output => sdk_enum_i32(kOutput),
    }
}

fn bounded_event_count(direction: crate::audio::BusDirection, count: i32) -> Result<usize> {
    if !(0..=crate::audio::MAX_NATIVE_EVENT_BUSES as i32).contains(&count) {
        return Err(Error::NativeEvent(NativeEventError::BusCount {
            direction,
            count,
        }));
    }
    Ok(count as usize)
}

fn checked_event_bus_info(
    direction: crate::audio::BusDirection,
    index: i32,
    result: i32,
    info: &BusInfo,
) -> Result<(crate::audio::NativeEventBusRole, usize)> {
    use crate::audio::NativeEventBusRole;
    let role = match info.busType {
        value if value == sdk_enum_i32(BusTypes_::kMain) => Some(NativeEventBusRole::Main),
        value if value == sdk_enum_i32(BusTypes_::kAux) => Some(NativeEventBusRole::Auxiliary),
        _ => None,
    };
    if result != kResultOk
        || info.mediaType != sdk_enum_i32(kEvent)
        || info.direction != event_direction(direction)
        || info.channelCount < 0
        || role.is_none()
    {
        return Err(Error::NativeEvent(NativeEventError::BusMetadata {
            direction,
            index,
            result,
        }));
    }
    Ok((role.expect("validated role"), info.channelCount as usize))
}

/// Map a sample offset within the caller's block onto one chunk of it.
///
/// Returns the offset rebased to the chunk (`0..frames`), or `None` when the offset belongs to
/// a different chunk. Anything scheduled past the end of the caller's block lands at the end of
/// the final chunk rather than being dropped — a note scheduled near `block_size` still sounds
/// when the device hands over a shorter block.
fn chunk_offset(
    sample_offset: i32,
    chunk_start: usize,
    frames: usize,
    is_last: bool,
) -> Option<i32> {
    let start = chunk_start as i64;
    let end = start + frames as i64;
    // A negative offset is undefined in VST3; treat it as the start of the block.
    let offset = i64::from(sample_offset.max(0));
    if offset < start {
        None
    } else if offset < end {
        Some((offset - start) as i32)
    } else if is_last {
        Some(frames.saturating_sub(1) as i32)
    } else {
        None
    }
}

/// Stage the events belonging to one chunk into the plugin-facing event list, rebasing each
/// offset to the chunk start (see [`chunk_offset`]). Replaces whatever the list held, so each
/// chunk of a split block sees exactly its own events, in order and with their spacing intact.
fn stage_chunk_events(
    queued: &mut [Option<PluginEvent>],
    list: &HostEventList,
    chunk_start: usize,
    frames: usize,
    is_last: bool,
) {
    list.reset_with(queued.iter_mut().filter_map(|slot| {
        let offset = chunk_offset(slot.as_ref()?.sample_offset, chunk_start, frames, is_last)?;
        slot.take().map(|mut event| {
            event.sample_offset = offset;
            event
        })
    }));
}

/// Ordered teardown for a component that has been initialized but whose `PluginImpl` doesn't
/// exist yet.
///
/// Between `IComponent::initialize` returning success and the finished `PluginImpl`, `load` can
/// still fail — and by then the plugin may have spawned threads and registered callbacks.
/// Releasing its interfaces and unloading the module without `terminate()` leaves that code
/// running inside memory the unload is about to unmap. This guard runs the same sequence
/// `Drop for PluginImpl` does, unless [`Self::disarm`] hands the job to the built plugin.
///
/// It holds its own references (COM refcounts), so `load` keeps using the originals as it
/// builds; the extra references are released when the guard drops either way.
struct InitializedComponent {
    // The failed-load owner preserves the same dependent-before-parent order.
    connection: Option<ConnectionPair>,
    controller: Option<ComPtr<IEditController>>,
    component: ComPtr<IComponent>,
    single_component: bool,
    armed: bool,
}

impl InitializedComponent {
    fn new(component: ComPtr<IComponent>) -> Self {
        Self {
            component,
            controller: None,
            single_component: false,
            connection: None,
            armed: true,
        }
    }

    /// Record the controller so a later failure disconnects and terminates it too.
    fn attach_controller(
        &mut self,
        controller: Option<ComPtr<IEditController>>,
        single_component: bool,
    ) {
        self.controller = controller;
        self.single_component = single_component;
    }

    fn attach_connection(&mut self, connection: Option<ConnectionPair>) {
        self.connection = connection;
    }

    /// Transfer teardown and release temporary COM refs before module handoff.
    fn take_connection(mut self) -> Option<ConnectionPair> {
        self.armed = false;
        self.connection.take()
    }
}

impl Drop for InitializedComponent {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        log::debug!("Plugin load failed after initialize; terminating the component");
        unsafe {
            terminate_component(
                &self.component,
                self.controller.as_ref(),
                self.single_component,
                self.connection.as_ref(),
            );
        }
    }
}

/// Disconnect and terminate a live component/controller pair, in VST3 order.
///
/// The mirror of the load sequence: break the component↔controller connection, terminate the
/// controller, then terminate the component. Many plugins (dual-component ones especially) rely
/// on `terminate()` to break that link before release and crash without it. A single-component
/// plugin is one object exposed as both halves, so it has no connection pair and is terminated
/// once, as the component.
unsafe fn terminate_component(
    component: &ComPtr<IComponent>,
    controller: Option<&ComPtr<IEditController>>,
    single_component: bool,
    connection: Option<&ConnectionPair>,
) {
    if let Some(connection) = connection {
        connection.disconnect();
    }
    if let Some(controller) = controller {
        if !single_component {
            controller.terminate();
        }
    }
    component.terminate();
}

impl Drop for PluginImpl {
    fn drop(&mut self) {
        // VST3 teardown order: detach the editor, stop processing, deactivate the component,
        // disconnect the component/controller connection points, terminate the controller and the
        // component, then drop the COM references. Many plugins (dual-component ones especially)
        // rely on `terminate()` to break the controller↔component link before release and crash
        // without it.
        //
        // The editor goes first. A view that is still `attached()` when the controller is
        // terminated — and then merely Released as a field, without `removed()` — leaves the
        // plugin's platform frame and its idle timer alive, pointing at a host window the caller
        // is about to destroy. `open_editor` and `close_editor` pair attach/removed correctly, but
        // a host that drops the plugin with the editor open (or is unwound past its own close)
        // never reaches `close_editor`, so do it here too. An isolated product
        // must explicitly close before dropping this owner and terminate its child
        // without native destruction if removal remains unresolved. Drop cannot
        // supply successful removal evidence for a failed native callback.
        if let Err(error) = PluginInternal::close_editor(self) {
            log::error!("native owner dropped after unresolved editor removal: {error}");
        }

        let _ = self.stop_processing();
        self._host_app.shutdown_data_exchange();

        unsafe {
            if self.is_active {
                self.set_component_active(false);
                self.is_active = false;
            }

            terminate_component(
                &self.component,
                self.controller.as_ref(),
                self.single_component,
                self.connection.as_ref(),
            );
        }
    }
}

/// The `ProcessContext.state` flags the host advertises each block: transport playing, with
/// a valid tempo, time signature, continuous sample time, and musical (quarter-note)
/// playhead. The last two are essential — without `kContTimeValid`/`kProjectTimeMusicValid`
/// a spec-conformant plugin treats the advancing `continousTimeSamples`/`projectTimeMusic`
/// (see [`advance_process_context`]) as invalid and ignores it. The `as u32` cast is needed
/// because the `StatesAndFlags_` constants are generated as `i32` on some targets (Windows)
/// and `u32` on others (macOS).
#[allow(clippy::unnecessary_cast)] // the `as u32` is needed where the constants are i32 (Windows)
const PROCESS_CONTEXT_STATE: u32 = (ProcessContext_::StatesAndFlags_::kPlaying
    | ProcessContext_::StatesAndFlags_::kTempoValid
    | ProcessContext_::StatesAndFlags_::kTimeSigValid
    | ProcessContext_::StatesAndFlags_::kContTimeValid
    | ProcessContext_::StatesAndFlags_::kProjectTimeMusicValid)
    as u32;

/// The `kPlaying` bit on its own, factored out of [`PROCESS_CONTEXT_STATE`] so the playing
/// state can be toggled at runtime without disturbing the validity flags.
#[allow(clippy::unnecessary_cast)] // the `as u32` is needed where the constant is i32 (Windows)
const PROCESS_CONTEXT_PLAYING: u32 = ProcessContext_::StatesAndFlags_::kPlaying as u32;

#[allow(clippy::unnecessary_cast)]
fn process_context_needs(requirements: Option<u32>, flag: u32) -> bool {
    match requirements {
        Some(requirements) => requirements & flag != 0,
        None => true,
    }
}

/// Advertise only requested fields with supplied values. Processors without
/// IProcessContextRequirements receive all available fields, never invented facts.
#[allow(clippy::unnecessary_cast)]
fn process_context_state(requirements: Option<u32>, playing: bool, available: u32) -> u32 {
    let Some(requirements) = requirements else {
        return if playing {
            available | PROCESS_CONTEXT_PLAYING
        } else {
            available & !PROCESS_CONTEXT_PLAYING
        };
    };

    use IProcessContextRequirements_::Flags_ as R;
    use ProcessContext_::StatesAndFlags_ as S;
    let mappings = [
        (R::kNeedSystemTime as u32, S::kSystemTimeValid as u32),
        (
            R::kNeedContinousTimeSamples as u32,
            S::kContTimeValid as u32,
        ),
        (
            R::kNeedProjectTimeMusic as u32,
            S::kProjectTimeMusicValid as u32,
        ),
        (R::kNeedBarPositionMusic as u32, S::kBarPositionValid as u32),
        (R::kNeedCycleMusic as u32, S::kCycleValid as u32),
        (R::kNeedSamplesToNextClock as u32, S::kClockValid as u32),
        (R::kNeedTempo as u32, S::kTempoValid as u32),
        (R::kNeedTimeSignature as u32, S::kTimeSigValid as u32),
        (R::kNeedChord as u32, S::kChordValid as u32),
        (R::kNeedFrameRate as u32, S::kSmpteValid as u32),
    ];
    let mut state = mappings
        .iter()
        .filter(|(required, valid)| requirements & required != 0 && available & valid != 0)
        .fold(0, |state, (_, valid)| state | valid);
    if requirements & R::kNeedTransportState as u32 != 0 {
        state |= available & S::kCycleActive as u32;
        if playing {
            state |= S::kPlaying as u32;
        }
    }
    state
}

fn current_system_time_nanos() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[allow(clippy::unnecessary_cast)]
fn update_cycle_context(
    context: &mut ProcessContext,
    requirements: Option<u32>,
    music: Option<[f64; 2]>,
) -> Result<()> {
    use ProcessContext_::StatesAndFlags_ as S;
    if music.is_some_and(|[start, end]| !start.is_finite() || !end.is_finite() || start >= end) {
        return Err(Error::InvalidParameter(
            "invalid VST3 cycle music bounds".to_owned(),
        ));
    }
    let cycle_bits = (S::kCycleActive | S::kCycleValid) as u32;
    let available = S::kCycleActive as u32
        | if music.is_some() {
            S::kCycleValid as u32
        } else {
            0
        };
    let facts = process_context_state(requirements, false, available);
    let [start, end] = music
        .filter(|_| facts & S::kCycleValid as u32 != 0)
        .unwrap_or_default();
    context.cycleStartMusic = start;
    context.cycleEndMusic = end;
    context.state = (context.state & !cycle_bits) | facts;
    Ok(())
}

/// Prove the complete half-open sample window before consuming any process input.
/// Continuous time is meaningful only when its optional validity bit is present.
fn checked_process_sample_end(ctx: &ProcessContext, frames: usize) -> Result<(i64, Option<i64>)> {
    let invalid = NativeEventError::InvalidFrames;
    let frames = i64::try_from(frames).map_err(|_| Error::NativeEvent(invalid))?;
    let project = ctx
        .projectTimeSamples
        .checked_add(frames)
        .ok_or(Error::NativeEvent(invalid))?;
    let continuous = if ctx.state & sdk_flag_bits::CONTINUOUS_TIME_VALID != 0 {
        Some(
            ctx.continousTimeSamples
                .checked_add(frames)
                .ok_or(Error::NativeEvent(invalid))?,
        )
    } else {
        None
    };
    Ok((project, continuous))
}

#[derive(Clone, Copy)]
struct ProcessTempoWindow<'a> {
    initial: Option<ProcessMusicalReference>,
    changes: &'a [ProcessTempoChange],
}

impl<'a> ProcessTempoWindow<'a> {
    fn new(
        initial: Option<ProcessMusicalReference>,
        changes: &'a [ProcessTempoChange],
        frames: usize,
    ) -> Result<Self> {
        if !changes.is_empty() && initial.is_none() {
            return Err(Error::MusicalTime(
                MusicalTimeError::MissingInitialReference,
            ));
        }
        let mut previous = 0;
        for (index, change) in changes.iter().enumerate() {
            let offset = change.sample_offset as usize;
            if offset <= previous || offset >= frames {
                return Err(Error::MusicalTime(MusicalTimeError::InvalidChangeOffset {
                    index,
                }));
            }
            previous = offset;
        }
        Ok(Self { initial, changes })
    }

    fn reference_at(self, offset: u32) -> Option<ProcessMusicalReference> {
        let count = self
            .changes
            .partition_point(|change| change.sample_offset <= offset);
        if count == 0 {
            self.initial
        } else {
            Some(self.changes[count - 1].reference)
        }
    }

    fn chunks(
        self,
        frames: usize,
        prepared_block: usize,
    ) -> impl Iterator<Item = (usize, usize, Option<ProcessMusicalReference>)> + 'a {
        let maximum = prepared_block.max(1);
        let mut offset = 0;
        let mut reference = self.initial;
        let mut changes = self.changes.iter().peekable();
        std::iter::from_fn(move || {
            if offset >= frames {
                return None;
            }
            if let Some(change) = changes.next_if(|change| change.sample_offset as usize == offset)
            {
                reference = Some(change.reference);
            }
            let end = changes
                .peek()
                .map_or(frames, |change| change.sample_offset as usize);
            let count = (end - offset).min(maximum);
            let chunk = (offset, count, reference);
            offset += count;
            Some(chunk)
        })
    }
}

fn preflight_musical_window(
    context: &ProcessContext,
    timeline: ProcessTempoWindow<'_>,
    prepared_rate: f64,
    frames: usize,
    prepared_block: usize,
) -> Result<()> {
    let Some(initial) = timeline.initial else {
        return Ok(());
    };
    if !prepared_rate.is_finite()
        || !(1.0..=f64::from(u32::MAX)).contains(&prepared_rate)
        || prepared_rate.fract() != 0.0
        || context.sampleRate != prepared_rate
    {
        return Err(Error::MusicalTime(MusicalTimeError::SampleRate));
    }
    let rate = prepared_rate as u32;
    if frames == 0 {
        initial
            .quarter_notes_at(context.projectTimeSamples, rate)
            .map_err(Error::MusicalTime)?;
    }
    // The caller has checked the complete signed extent. Every chunk is a
    // subrange of that extent, including the last exclusive sample.
    for (offset, count, reference) in timeline.chunks(frames, prepared_block) {
        let reference = reference.expect("anchored tempo window");
        let start = context.projectTimeSamples + offset as i64;
        reference
            .quarter_notes_at(start, rate)
            .map_err(Error::MusicalTime)?;
        reference
            .quarter_notes_at(start + count as i64, rate)
            .map_err(Error::MusicalTime)?;
    }
    Ok(())
}

#[allow(clippy::unnecessary_cast)]
fn update_musical_context(
    context: &mut ProcessContext,
    requirements: Option<u32>,
    reference: ProcessMusicalReference,
    rate: u32,
) -> Result<()> {
    use ProcessContext_::StatesAndFlags_ as S;
    let beat = reference
        .quarter_notes_at(context.projectTimeSamples, rate)
        .map_err(Error::MusicalTime)?;
    let bar = reference
        .bar_start_at(context.projectTimeSamples, rate)
        .map_err(Error::MusicalTime)?;
    let (numerator, denominator) = reference.time_signature().unwrap_or_default();
    let tempo_fields = (S::kProjectTimeMusicValid | S::kTempoValid) as u32;
    let meter_fields = (S::kBarPositionValid | S::kTimeSigValid) as u32;
    let available = tempo_fields | if bar.is_some() { meter_fields } else { 0 };

    context.projectTimeMusic = beat;
    context.tempo = reference.tempo_bpm();
    context.barPositionMusic = bar.unwrap_or_default();
    context.timeSigNumerator = i32::from(numerator);
    context.timeSigDenominator = i32::from(denominator);
    context.state = (context.state & !(tempo_fields | meter_fields))
        | process_context_state(requirements, false, available);
    Ok(())
}

/// Advance the transport in a `ProcessContext` by `frames` samples after a processed block.
/// Keeps `continousTimeSamples`/`projectTimeSamples` (and the musical playhead derived from
/// the current tempo) moving so tempo-synced plugins don't see a frozen time-0.
#[allow(clippy::unnecessary_cast)]
fn advance_process_context(
    ctx: &mut ProcessContext,
    transport_tempo: f64,
    anchored: Option<(crate::audio::ProcessMusicalReference, u32)>,
    frames: usize,
) -> Result<()> {
    use ProcessContext_::StatesAndFlags_ as S;
    let (project, continuous) = checked_process_sample_end(ctx, frames)?;
    let musical_position = if let Some((reference, rate)) = anchored {
        if ctx.sampleRate != f64::from(rate) {
            return Err(Error::MusicalTime(MusicalTimeError::SampleRate));
        }
        Some(
            reference
                .quarter_notes_at(project, rate)
                .map_err(Error::MusicalTime)?,
        )
    } else {
        None
    };
    let bar_position = anchored
        .map(|(reference, rate)| reference.bar_start_at(project, rate))
        .transpose()
        .map_err(Error::MusicalTime)?
        .flatten();
    ctx.projectTimeSamples = project;
    if let Some(continuous) = continuous {
        ctx.continousTimeSamples = continuous;
    }
    if ctx.state & S::kSystemTimeValid as u32 != 0 && ctx.sampleRate > 0.0 {
        let nanos = (frames as f64 * 1_000_000_000.0 / ctx.sampleRate).round() as i64;
        ctx.systemTime = ctx.systemTime.saturating_add(nanos);
    }
    if let Some(position) = musical_position {
        ctx.projectTimeMusic = position;
    } else if ctx.state & S::kProjectTimeMusicValid as u32 != 0 && ctx.sampleRate > 0.0 {
        // Quarter notes elapsed = seconds * (BPM / 60).
        let secs = ctx.projectTimeSamples as f64 / ctx.sampleRate;
        ctx.projectTimeMusic = secs * (transport_tempo / 60.0);
    }
    if let Some(start) = bar_position {
        ctx.barPositionMusic = start;
    }
    Ok(())
}

#[cfg(test)]
mod process_buffer_tests {
    use super::*;

    fn buses(channels: &[i32]) -> Vec<AudioBusBuffers> {
        channels
            .iter()
            .map(|&num_channels| {
                let mut bus: AudioBusBuffers = unsafe { std::mem::zeroed() };
                bus.numChannels = num_channels;
                bus
            })
            .collect()
    }

    /// An inactive bus still gets a full channel-pointer array — the spec requires the array
    /// itself for every bus and only permits the *addresses* in it to be null. Sample storage is
    /// allocated for active channels only.
    #[test]
    fn typed_buffers_give_inactive_buses_an_array_of_null_channel_pointers() {
        let inputs = buses(&[2, 1, 4]);
        let outputs = buses(&[2]);
        let samples =
            build_typed_sample_buffers::<f64>(32, &inputs, &[true, false, true], &outputs, &[true]);

        assert_eq!(samples.inputs.len(), 6);
        assert_eq!(
            samples
                .input_channel_ptrs
                .0
                .iter()
                .map(Vec::len)
                .collect::<Vec<_>>(),
            [2, 1, 4]
        );
        assert!(samples.input_channel_ptrs.0[1].iter().all(|p| p.is_null()));
        assert!(samples.input_channel_ptrs.0[0]
            .iter()
            .chain(&samples.input_channel_ptrs.0[2])
            .all(|p| !p.is_null()));
        assert_eq!(samples.outputs.len(), 2);
    }

    #[test]
    fn sample64_storage_converts_to_and_from_the_public_f32_buffers() {
        let mut storage = HostSampleBuffers::F64(build_typed_sample_buffers(
            4,
            &buses(&[1]),
            &[true],
            &buses(&[1]),
            &[true],
        ));
        storage.copy_inputs_from(&[vec![0.25, -0.5, 1.0, 0.0]], 0, 4);
        let HostSampleBuffers::F64(samples) = &mut storage else {
            unreachable!()
        };
        assert_eq!(samples.inputs[0], [0.25, -0.5, 1.0, 0.0]);
        samples.outputs[0].copy_from_slice(&[0.5, -0.25, 2.0, 0.0]);
        let mut outputs = vec![vec![0.0; 4]];
        let output_buses = buses(&[1]);
        storage.copy_outputs_to(&mut outputs, 0, 4, &output_buses, &[true]);
        assert_eq!(outputs[0], [0.5, -0.25, 2.0, 0.0]);
    }

    #[test]
    fn bus_buffers_route_active_buses_without_flattening_inactive_slots() {
        let input_buses = buses(&[2, 1, 1]);
        let output_buses = buses(&[1, 2, 1]);
        let active = [true, false, true];
        let mut storage = HostSampleBuffers::F32(build_typed_sample_buffers(
            4,
            &input_buses,
            &active,
            &output_buses,
            &active,
        ));
        let inputs = vec![
            AudioBusBuffer {
                active: true,
                channels: vec![vec![1.0; 4], vec![2.0; 4]],
            },
            AudioBusBuffer {
                active: false,
                channels: vec![vec![99.0; 4]],
            },
            AudioBusBuffer {
                active: true,
                channels: vec![vec![3.0; 4]],
            },
        ];
        storage.copy_inputs_from_buses(&inputs, 0, 4, &input_buses, &active);
        let HostSampleBuffers::F32(samples) = &mut storage else {
            unreachable!()
        };
        assert_eq!(samples.inputs[0], [1.0; 4]);
        assert_eq!(samples.inputs[1], [2.0; 4]);
        assert_eq!(samples.inputs[2], [3.0; 4]);

        samples.outputs[0].fill(4.0);
        samples.outputs[1].fill(5.0);
        let mut outputs = vec![
            AudioBusBuffer::new(1, 4, true),
            AudioBusBuffer::new(2, 4, false),
            AudioBusBuffer::new(1, 4, true),
        ];
        outputs[1].channels[0].fill(99.0);
        outputs[1].channels[1].fill(99.0);
        storage.copy_outputs_to_buses(&mut outputs, 0, 4, &output_buses, &active);
        assert_eq!(outputs[0].channels[0], [4.0; 4]);
        assert_eq!(outputs[1].channels[0], [0.0; 4]);
        assert_eq!(outputs[1].channels[1], [0.0; 4]);
        assert_eq!(outputs[2].channels[0], [5.0; 4]);
    }

    #[test]
    fn silence_flags_are_computed_per_bus_and_inactive_slots_are_silent() {
        let mut storage = HostSampleBuffers::F32(build_typed_sample_buffers(
            4,
            &buses(&[2, 1]),
            &[true, false],
            &buses(&[2]),
            &[true],
        ));
        storage.copy_inputs_from(&[vec![0.0, 0.0, 0.0, 0.0], vec![0.0, 0.5, 0.0, 0.0]], 0, 4);
        let mut input_buses = buses(&[2, 1]);
        storage.update_input_silence_flags(&mut input_buses, &[true, false], 4);
        assert_eq!(input_buses[0].silenceFlags, 0b01);
        assert_eq!(input_buses[1].silenceFlags, 0b1);
    }

    #[test]
    fn output_samples_survive_incorrect_plugin_silence_flags() {
        let mut storage = HostSampleBuffers::F32(build_typed_sample_buffers(
            4,
            &[],
            &[],
            &buses(&[2]),
            &[true],
        ));
        let HostSampleBuffers::F32(samples) = &mut storage else {
            unreachable!()
        };
        samples.outputs[0].copy_from_slice(&[0.5, 0.5, 0.5, 0.5]);
        samples.outputs[1].copy_from_slice(&[0.25, 0.25, 0.25, 0.25]);
        let mut output_buses = buses(&[2]);
        output_buses[0].silenceFlags = 0b01;

        let mut outputs = vec![vec![9.0; 4], vec![9.0; 4]];
        storage.copy_outputs_to(&mut outputs, 0, 4, &output_buses, &[true]);
        assert_eq!(outputs[0], [0.5; 4]);
        assert_eq!(outputs[1], [0.25; 4]);
    }

    #[test]
    fn unwritten_output_is_silent_when_audio_windows_change_size() {
        let mut storage = HostSampleBuffers::F64(build_typed_sample_buffers(
            4,
            &[],
            &[],
            &buses(&[2]),
            &[true],
        ));
        let HostSampleBuffers::F64(samples) = &mut storage else {
            unreachable!()
        };
        let mut output_buses = buses(&[2]);
        prepare_output_silence_flags(&mut output_buses, &[true]);
        samples.outputs[0].fill(0.5);
        samples.outputs[1].fill(0.25);
        let mut outputs = vec![vec![9.0; 4]; 2];
        storage.clear_outputs(2);
        storage.copy_outputs_to(&mut outputs, 1, 2, &output_buses, &[true]);
        assert_eq!(outputs, [[9.0, 0.0, 0.0, 9.0]; 2]);
        storage.clear_outputs(4);
        storage.copy_outputs_to(&mut outputs, 0, 4, &output_buses, &[true]);
        assert_eq!(outputs, [[0.0; 4]; 2]);
    }

    #[test]
    fn host_silence_hints_preserve_signed_zero_and_processing_prefix() {
        let layout = buses(&[5, 1]);
        let active = [true, false];
        for use_f64 in [false, true] {
            let mut storage = if use_f64 {
                HostSampleBuffers::F64(build_typed_sample_buffers(
                    3, &layout, &active, &layout, &active,
                ))
            } else {
                HostSampleBuffers::F32(build_typed_sample_buffers(
                    3, &layout, &active, &layout, &active,
                ))
            };
            let input = [
                vec![0.0, 0.0, 1.0],
                vec![-0.0, -0.0, 1.0],
                vec![0.0, -0.0, 1.0],
                vec![f32::from_bits(1), 0.0, 0.0],
                vec![0.25, 0.0, 0.0],
            ];
            storage.copy_inputs_from(&input, 0, 3);
            if let HostSampleBuffers::F64(samples) = &mut storage {
                samples.inputs[3][0] = f64::from_bits(1);
            }
            let mut input_buses = buses(&[5, 1]);
            storage.update_input_silence_flags(&mut input_buses, &active, 2);
            assert_eq!(input_buses[0].silenceFlags, 0b00001, "f64={use_f64}");
            assert_eq!(input_buses[1].silenceFlags, 1);

            match &mut storage {
                HostSampleBuffers::F32(samples) => {
                    for (destination, source) in samples.outputs.iter_mut().zip(&input) {
                        destination.copy_from_slice(source);
                    }
                }
                HostSampleBuffers::F64(samples) => {
                    for (destination, source) in samples.outputs.iter_mut().zip(&input) {
                        for (to, from) in destination.iter_mut().zip(source) {
                            *to = *from as f64;
                        }
                    }
                    samples.outputs[3][0] = f64::from_bits(1);
                }
            }
            let mut output_buses = buses(&[5, 1]);
            // A plugin can report silence for a channel it populated. Both
            // output APIs must retain the exact PCM in that case.
            output_buses[0].silenceFlags = 0b10010;

            let mut flat = vec![vec![9.0; 4]; 5];
            storage.copy_outputs_to(&mut flat, 1, 2, &output_buses, &active);
            let mut routed = vec![
                AudioBusBuffer::new(5, 4, true),
                AudioBusBuffer::new(1, 4, false),
            ];
            for bus in &mut routed {
                for channel in &mut bus.channels {
                    channel.fill(9.0);
                }
            }
            storage.copy_outputs_to_buses(&mut routed, 1, 2, &output_buses, &active);
            for (channel, expected) in input.iter().enumerate() {
                for (sample, expected) in expected.iter().take(2).enumerate() {
                    let expected = if use_f64 && (channel, sample) == (3, 0) {
                        0.0
                    } else {
                        *expected
                    };
                    assert_eq!(flat[channel][sample + 1].to_bits(), expected.to_bits());
                    assert_eq!(
                        routed[0].channels[channel][sample + 1].to_bits(),
                        expected.to_bits()
                    );
                }
                assert_eq!(flat[channel][0], 9.0);
                assert_eq!(flat[channel][3], 9.0);
            }
            assert_eq!(routed[1].channels[0], [9.0, 0.0, 0.0, 9.0]);
        }
    }

    #[test]
    fn absent_input_storage_keeps_silent_channel_hints() {
        for storage in [
            HostSampleBuffers::F32(build_typed_sample_buffers(2, &[], &[], &[], &[])),
            HostSampleBuffers::F64(build_typed_sample_buffers(2, &[], &[], &[], &[])),
        ] {
            let mut input = buses(&[1]);
            storage.update_input_silence_flags(&mut input, &[true], 2);
            assert_eq!(input[0].silenceFlags, 1);
        }
    }

    #[test]
    fn zero_sample_flush_hides_then_restores_all_audio_buses() {
        let mut input_bus: AudioBusBuffers = unsafe { std::mem::zeroed() };
        let mut output_bus: AudioBusBuffers = unsafe { std::mem::zeroed() };
        let mut process_data: ProcessData = unsafe { std::mem::zeroed() };
        process_data.numInputs = 1;
        process_data.numOutputs = 1;
        process_data.inputs = &mut input_bus;
        process_data.outputs = &mut output_bus;
        let original_inputs = process_data.inputs;
        let original_outputs = process_data.outputs;

        let saved = hide_audio_io_for_zero_sample(&mut process_data, 0);
        assert_eq!(process_data.numInputs, 0);
        assert_eq!(process_data.numOutputs, 0);
        assert!(process_data.inputs.is_null());
        assert!(process_data.outputs.is_null());

        restore_process_audio_io(&mut process_data, saved);
        assert_eq!(process_data.numInputs, 1);
        assert_eq!(process_data.numOutputs, 1);
        assert_eq!(process_data.inputs, original_inputs);
        assert_eq!(process_data.outputs, original_outputs);
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    #[allow(clippy::unnecessary_cast)] // `as u32` needed where the constants are i32 (Windows)
    fn cycle_activity_and_musical_bounds_have_independent_requirements() {
        use IProcessContextRequirements_::Flags_ as R;
        use ProcessContext_::StatesAndFlags_ as S;
        let active = S::kCycleActive as u32;
        let valid = S::kCycleValid as u32;
        for (requirements, expected) in [
            (None, active | valid),
            (Some(R::kNeedTransportState as u32), active),
            (Some(R::kNeedCycleMusic as u32), valid),
            (Some(0), 0),
        ] {
            let mut context: ProcessContext = unsafe { std::mem::zeroed() };
            update_cycle_context(&mut context, requirements, Some([2.0, 3.0])).unwrap();
            context.state = process_context_state(requirements, true, context.state);
            assert_eq!(context.state & (active | valid), expected);
            assert_eq!(
                [context.cycleStartMusic, context.cycleEndMusic],
                if expected & valid != 0 {
                    [2.0, 3.0]
                } else {
                    [0.0; 2]
                },
            );
            update_cycle_context(&mut context, requirements, None).unwrap();
            assert_eq!(context.state & (active | valid), expected & active);
            assert_eq!([context.cycleStartMusic, context.cycleEndMusic], [0.0; 2]);
        }
    }

    #[test]
    fn process_context_state_advertises_playhead_validity() {
        // The advancing continous/musical playhead is only honored by conformant plugins if
        // its validity flags are set.
        use ProcessContext_::StatesAndFlags_ as F;
        assert_ne!(PROCESS_CONTEXT_STATE & F::kPlaying as u32, 0);
        assert_ne!(PROCESS_CONTEXT_STATE & F::kTempoValid as u32, 0);
        assert_ne!(PROCESS_CONTEXT_STATE & F::kTimeSigValid as u32, 0);
        assert_ne!(PROCESS_CONTEXT_STATE & F::kContTimeValid as u32, 0);
        assert_ne!(PROCESS_CONTEXT_STATE & F::kProjectTimeMusicValid as u32, 0);
    }

    #[test]
    #[allow(clippy::unnecessary_cast)] // `as u32` needed where the constants are i32 (Windows)
    fn process_context_state_toggles_playing_without_disturbing_validity() {
        use ProcessContext_::StatesAndFlags_ as F;
        let playing = process_context_state(None, true, PROCESS_CONTEXT_STATE);
        let stopped = process_context_state(None, false, PROCESS_CONTEXT_STATE);
        // kPlaying tracks the playing flag.
        assert_ne!(playing & F::kPlaying as u32, 0);
        assert_eq!(stopped & F::kPlaying as u32, 0);
        // The validity flags survive in both states.
        for flag in [
            F::kTempoValid as u32,
            F::kTimeSigValid as u32,
            F::kContTimeValid as u32,
            F::kProjectTimeMusicValid as u32,
        ] {
            assert_ne!(playing & flag, 0);
            assert_ne!(stopped & flag, 0);
        }
    }

    #[test]
    fn advance_moves_playhead_and_musical_time() {
        let mut ctx: ProcessContext = unsafe { std::mem::zeroed() };
        ctx.sampleRate = 48_000.0;
        ctx.tempo = 120.0;
        ctx.state = PROCESS_CONTEXT_STATE;
        // One second of audio at 48 kHz in 512-sample blocks.
        let blocks = 48_000 / 512;
        for _ in 0..blocks {
            advance_process_context(&mut ctx, 120.0, None, 512).unwrap();
        }
        let advanced = (blocks * 512) as i64;
        assert_eq!(ctx.projectTimeSamples, advanced);
        assert_eq!(ctx.continousTimeSamples, advanced);
        // ~0.992 s elapsed at 120 BPM → ~1.98 quarter notes; just assert it moved forward.
        assert!(ctx.projectTimeMusic > 1.9 && ctx.projectTimeMusic < 2.1);
    }

    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn unavailable_context_fields_remain_invalid_after_advance() {
        use IProcessContextRequirements_::Flags_ as R;
        let requirements = R::kNeedTempo as u32 | R::kNeedContinousTimeSamples as u32;
        assert_eq!(process_context_state(Some(requirements), false, 0), 0);
        let mut ctx: ProcessContext = unsafe { std::mem::zeroed() };
        ctx.sampleRate = 48_000.0;
        ctx.projectTimeSamples = -17;
        advance_process_context(&mut ctx, 120.0, None, 4).unwrap();
        assert_eq!(ctx.projectTimeSamples, -13);
        assert_eq!(ctx.state, 0);
        assert_eq!(ctx.continousTimeSamples, 0);
        assert_eq!(ctx.projectTimeMusic, 0.0);
        assert_eq!(ctx.tempo, 0.0);
    }

    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn explicit_requirements_advertise_only_requested_fields() {
        use IProcessContextRequirements_::Flags_ as R;
        use ProcessContext_::StatesAndFlags_ as S;
        let requirements = R::kNeedTempo as u32 | R::kNeedContinousTimeSamples as u32;
        let state = process_context_state(Some(requirements), true, PROCESS_CONTEXT_STATE);
        assert_ne!(state & S::kTempoValid as u32, 0);
        assert_ne!(state & S::kContTimeValid as u32, 0);
        assert_eq!(state & S::kPlaying as u32, 0);
        assert_eq!(state & S::kTimeSigValid as u32, 0);
        assert_eq!(state & S::kProjectTimeMusicValid as u32, 0);
    }
}

#[cfg(test)]
mod chunked_block_tests {
    use super::*;
    use crate::internal::com_implementations::create_event_list;

    fn note_on_at(offset: i32, pitch: i16) -> PluginEvent {
        PluginEvent {
            bus_index: 0,
            sample_offset: offset,
            ppq_position: 0.0,
            flags: 0,
            data: crate::midi::PluginEventData::NoteOn {
                channel: 0,
                pitch,
                tuning: 0.0,
                velocity: 1.0,
                length: 0,
                note_id: -1,
            },
        }
    }

    /// Read back what the plugin would see: `(sampleOffset, pitch)` per staged event.
    fn staged(list: &HostEventList) -> Vec<(i32, i16)> {
        let mut out = Vec::new();
        list.drain_each(|e| {
            let crate::midi::PluginEventData::NoteOn { pitch, .. } = e.data else {
                panic!("expected note on");
            };
            out.push((e.sample_offset, pitch))
        });
        out
    }

    /// A device block larger than the configured block size is split into chunks, and each
    /// queued event has to land in the chunk that actually contains its offset — rebased to
    /// that chunk. Routing everything to chunk 0 (clamped to its end) fires late events ~20 ms
    /// early and collapses the spacing between them.
    #[test]
    fn events_are_routed_to_the_chunk_that_contains_them() {
        // A 2048-frame device block processed in 512-frame chunks.
        let mut queued = [
            Some(note_on_at(0, 60)),    // chunk 0, offset 0
            Some(note_on_at(100, 61)),  // chunk 0, offset 100
            Some(note_on_at(512, 62)),  // chunk 1, offset 0 (first sample of the chunk)
            Some(note_on_at(1500, 63)), // chunk 2, offset 476
        ];
        let list = create_event_list();

        stage_chunk_events(&mut queued, &list, 0, 512, false);
        assert_eq!(staged(&list), vec![(0, 60), (100, 61)]);

        stage_chunk_events(&mut queued, &list, 512, 512, false);
        assert_eq!(staged(&list), vec![(0, 62)]);

        stage_chunk_events(&mut queued, &list, 1024, 512, false);
        assert_eq!(staged(&list), vec![(476, 63)]);

        // The final chunk holds nothing: every event was delivered exactly once, earlier.
        stage_chunk_events(&mut queued, &list, 1536, 512, true);
        assert_eq!(staged(&list), Vec::new());
    }

    /// Offsets past the end of the caller's block still have to sound; they collapse into the
    /// last chunk rather than being dropped (the pre-split behaviour, preserved).
    #[test]
    fn offsets_past_the_block_land_in_the_final_chunk() {
        let mut queued = [Some(note_on_at(9_000, 64)), Some(note_on_at(-5, 65))];
        let list = create_event_list();

        // A non-final chunk ignores the overshoot; the negative offset is treated as 0.
        stage_chunk_events(&mut queued, &list, 0, 512, false);
        assert_eq!(staged(&list), vec![(0, 65)]);

        // The final chunk absorbs it at its last sample.
        stage_chunk_events(&mut queued, &list, 512, 512, true);
        assert_eq!(staged(&list), vec![(511, 64)]);
    }

    /// A block that fits in one chunk keeps the old semantics: exact offsets inside the block,
    /// anything past the end clamped to its last sample.
    #[test]
    fn single_chunk_block_clamps_to_its_own_length() {
        let mut queued = [
            Some(note_on_at(0, 60)),
            Some(note_on_at(200, 61)),
            Some(note_on_at(999, 62)),
        ];
        let list = create_event_list();

        stage_chunk_events(&mut queued, &list, 0, 256, true);
        assert_eq!(staged(&list), vec![(0, 60), (200, 61), (255, 62)]);
    }

    #[test]
    fn chunk_offset_maps_each_offset_once() {
        // Every offset in a 3-chunk block belongs to exactly one chunk.
        let chunks = [
            (0usize, 512usize, false),
            (512, 512, false),
            (1024, 512, true),
        ];
        for offset in [0, 1, 511, 512, 1023, 1024, 1535] {
            let hits: Vec<_> = chunks
                .iter()
                .filter_map(|&(start, frames, last)| {
                    chunk_offset(offset, start, frames, last).map(|o| (start, o))
                })
                .collect();
            assert_eq!(hits.len(), 1, "offset {offset} routed to {hits:?}");
            let (start, rebased) = hits[0];
            assert_eq!(start as i32 + rebased, offset);
        }
    }
}

#[cfg(test)]
mod output_midi_tests {
    use super::*;

    fn blank_event() -> Event {
        unsafe { std::mem::zeroed() }
    }

    #[test]
    fn converts_note_on() {
        let mut e = blank_event();
        e.r#type = kNoteOnEvent as u16;
        e.__field0.noteOn.channel = 0;
        e.__field0.noteOn.pitch = 60;
        e.__field0.noteOn.velocity = 1.0;
        assert_eq!(
            event_to_midi(&e),
            Some(MidiEvent::NoteOn {
                channel: MidiChannel::Ch1,
                note: 60,
                velocity: 127
            })
        );
    }

    #[test]
    fn converts_note_off() {
        let mut e = blank_event();
        e.r#type = kNoteOffEvent as u16;
        e.__field0.noteOff.channel = 1;
        e.__field0.noteOff.pitch = 64;
        e.__field0.noteOff.velocity = 0.0;
        assert_eq!(
            event_to_midi(&e),
            Some(MidiEvent::NoteOff {
                channel: MidiChannel::Ch2,
                note: 64,
                velocity: 0
            })
        );
    }

    #[test]
    fn converts_legacy_cc_and_pitchbend() {
        // A plain CC.
        let mut cc = blank_event();
        cc.r#type = kLegacyMIDICCOutEvent as u16;
        cc.__field0.midiCCOut.controlNumber = 1; // mod wheel
        cc.__field0.midiCCOut.channel = 0;
        cc.__field0.midiCCOut.value = 64;
        assert_eq!(
            event_to_midi(&cc),
            Some(MidiEvent::ControlChange {
                channel: MidiChannel::Ch1,
                controller: 1,
                value: 64
            })
        );

        // Pitch bend round-trips the 14-bit value (LSB in value, MSB in value2).
        let mut pb = blank_event();
        pb.r#type = kLegacyMIDICCOutEvent as u16;
        pb.__field0.midiCCOut.controlNumber = ControllerNumbers_::kPitchBend as u8;
        pb.__field0.midiCCOut.channel = 0;
        pb.__field0.midiCCOut.value = (10000 & 0x7F) as std::os::raw::c_char;
        pb.__field0.midiCCOut.value2 = ((10000 >> 7) & 0x7F) as std::os::raw::c_char;
        assert_eq!(
            event_to_midi(&pb),
            Some(MidiEvent::PitchBend {
                channel: MidiChannel::Ch1,
                value: 10000
            })
        );
    }

    #[test]
    fn ignores_unknown_event_types() {
        let mut e = blank_event();
        e.r#type = 9999;
        assert_eq!(event_to_midi(&e), None);
    }

    /// MIDI's velocity-0 note-on is a note-off alias, and VST3 has no running status to express
    /// it. Emitting a zero-velocity `kNoteOnEvent` leaves the plugin sounding the voice while
    /// the host's note tracker has already counted the release, so `midi_panic` cannot clear it.
    #[test]
    fn velocity_zero_note_on_is_written_as_a_note_off() {
        let mut e = blank_event();
        let released = write_midi_note_on(&mut e, MidiChannel::Ch1, 60, 0);
        assert!(released);
        assert_eq!(
            event_to_midi(&e),
            Some(MidiEvent::NoteOff {
                channel: MidiChannel::Ch1,
                note: 60,
                velocity: 0
            })
        );
    }

    #[test]
    fn ordinary_note_on_is_written_as_a_note_on() {
        let mut e = blank_event();
        let released = write_midi_note_on(&mut e, MidiChannel::Ch2, 64, 127);
        assert!(!released);
        assert_eq!(
            event_to_midi(&e),
            Some(MidiEvent::NoteOn {
                channel: MidiChannel::Ch2,
                note: 64,
                velocity: 127
            })
        );
    }

    #[test]
    fn note_off_keeps_its_release_velocity() {
        let mut e = blank_event();
        write_note_off_event(&mut e, MidiChannel::Ch1, 60, 64);
        assert_eq!(
            event_to_midi(&e),
            Some(MidiEvent::NoteOff {
                channel: MidiChannel::Ch1,
                note: 60,
                velocity: 64
            })
        );
    }
}

#[cfg(test)]
mod midi_mapping_cache_tests {
    use super::*;

    /// The mapping table is `buses × 16 × 131` entries, so the bus count a plugin reports sizes
    /// a host allocation. An implausible (or hostile) count must not be taken at face value.
    #[test]
    fn bus_count_is_clamped_to_a_sane_range() {
        assert_eq!(midi_mapping_bus_count(-1), 0);
        assert_eq!(midi_mapping_bus_count(0), 0);
        assert_eq!(midi_mapping_bus_count(1), 1);
        assert_eq!(midi_mapping_bus_count(i32::MAX), MAX_MIDI_MAPPING_BUSES);
    }

    #[test]
    fn mapping_table_includes_vst3_program_change_controller() {
        let mut cache = MidiMappingCache {
            buses: 1,
            assignments: vec![None; MIDI_CHANNEL_COUNT * MIDI_CONTROLLER_COUNT],
        };
        let controller = ControllerNumbers_::kCtrlProgramChange as u16;
        let index = cache
            .index(0, MidiChannel::Ch16.as_index() as i16, controller)
            .expect("program change must fit in the MIDI mapping table");
        cache.assignments[index] = Some(42);

        assert_eq!(cache.get(0, 15, controller), Some(42));
    }
}

#[cfg(test)]
mod editor_scale_tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use vst3::Class;

    /// A view that implements `IPlugViewContentScaleSupport` and declines the factor, which is
    /// what JUCE editors do on macOS.
    struct DecliningScaleView {
        calls: Arc<AtomicUsize>,
        result: Arc<AtomicI32>,
    }

    impl Class for DecliningScaleView {
        type Interfaces = (IPlugView, IPlugViewContentScaleSupport);
    }

    impl IPlugViewTrait for DecliningScaleView {
        unsafe fn isPlatformTypeSupported(&self, _type: FIDString) -> tresult {
            kResultOk
        }
        unsafe fn attached(&self, _parent: *mut std::ffi::c_void, _type: FIDString) -> tresult {
            kResultOk
        }
        unsafe fn removed(&self) -> tresult {
            kResultOk
        }
        unsafe fn onWheel(&self, _distance: f32) -> tresult {
            kResultOk
        }
        unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultOk
        }
        unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultOk
        }
        unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
            *size = ViewRect {
                left: 0,
                top: 0,
                right: 640,
                bottom: 480,
            };
            kResultOk
        }
        unsafe fn onSize(&self, _new_size: *mut ViewRect) -> tresult {
            kResultOk
        }
        unsafe fn onFocus(&self, _state: TBool) -> tresult {
            kResultOk
        }
        unsafe fn setFrame(&self, _frame: *mut IPlugFrame) -> tresult {
            kResultOk
        }
        unsafe fn canResize(&self) -> tresult {
            kResultTrue
        }
        unsafe fn checkSizeConstraint(&self, _rect: *mut ViewRect) -> tresult {
            kResultOk
        }
    }

    impl IPlugViewContentScaleSupportTrait for DecliningScaleView {
        unsafe fn setContentScaleFactor(&self, _factor: f32) -> tresult {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.load(Ordering::SeqCst)
        }
    }

    fn view(result: i32) -> (ComPtr<IPlugView>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let wrapper = ComWrapper::new(DecliningScaleView {
            calls: Arc::clone(&calls),
            result: Arc::new(AtomicI32::new(result)),
        });
        (wrapper.to_com_ptr::<IPlugView>().expect("view"), calls)
    }

    /// The open path asks every view for its scale factor, and a view that answers
    /// `kResultFalse` has *declined* — which is what JUCE editors do on macOS. Treating a
    /// decline as an error takes "Open GUI" away from every JUCE plugin on the platform, so the
    /// open path must never see one.
    #[test]
    fn a_declined_scale_factor_is_not_an_error() {
        let (view, calls) = view(kResultFalse);
        let accepted = unsafe { set_view_scale_factor(&view, 1.0) };
        assert!(!accepted.expect("a decline is not an error"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_accepted_scale_factor_reports_support() {
        let (view, calls) = view(kResultOk);
        assert!(unsafe { set_view_scale_factor(&view, 2.0) }.expect("accepted"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// A nonsensical *request* is still the caller's bug, and stays an error.
    #[test]
    fn a_nonsensical_scale_factor_is_rejected_without_reaching_the_view() {
        let (view, calls) = view(kResultOk);
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert!(
                unsafe { set_view_scale_factor(&view, bad) }.is_err(),
                "{bad}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

fn service_controller_parameter_prefix(
    controller: &Option<ComPtr<IEditController>>,
    pending: &ArrayQueue<(u32, f64)>,
) {
    // Bounded storage is not bounded work when another producer or a native
    // callback replenishes it. Admit only the entry prefix, without a lock,
    // allocation, or draining any callbacks/author source on the side.
    let count = pending.len();
    for _ in 0..count {
        let Some((id, value)) = pending.pop() else {
            break;
        };
        apply_controller_value(controller, id, value);
    }
}

fn apply_controller_value(controller: &Option<ComPtr<IEditController>>, id: u32, value: f64) {
    let Some(controller) = controller.as_ref() else {
        return;
    };
    let result = unsafe { controller.setParamNormalized(id, value) };
    if result != kResultOk && result != kResultTrue {
        log::debug!(
            "setParamNormalized({id}) returned {result:#x}; applying anyway \
                 (many plugins report kResultFalse on success)"
        );
    }
}

fn process_audio_bus_layout(
    process_data: &Option<Box<HostProcessData>>,
    activation: &BusActivationState,
) -> Result<AudioBusLayout> {
    let data = process_data
        .as_ref()
        .ok_or_else(|| Error::Other("Process data not initialized".to_string()))?;
    let side = |buses: &[AudioBusBuffers], active: &[bool]| {
        buses
            .iter()
            .enumerate()
            .map(|(index, bus)| AudioBusConfig {
                channel_count: bus.numChannels.max(0) as usize,
                active: active.get(index).copied().unwrap_or(false),
            })
            .collect()
    };
    Ok(AudioBusLayout {
        inputs: side(&data.input_bus_buffers, &activation.audio_inputs),
        outputs: side(&data.output_bus_buffers, &activation.audio_outputs),
    })
}

fn validate_process_bus_buffers(
    process_data: &Option<Box<HostProcessData>>,
    activation: &BusActivationState,
    buffers: &BusAudioBuffers,
) -> Result<()> {
    let data = process_data
        .as_ref()
        .ok_or_else(|| Error::Other("Process data not initialized".to_string()))?;
    let validate = |label: &str,
                    supplied: &[AudioBusBuffer],
                    expected: &[AudioBusBuffers],
                    active: &[bool]|
     -> Result<()> {
        if supplied.len() != expected.len() {
            return Err(Error::Other(format!(
                "{label} bus count mismatch: expected {}, got {}",
                expected.len(),
                supplied.len()
            )));
        }
        for (index, (supplied, expected)) in supplied.iter().zip(expected).enumerate() {
            let expected_active = active.get(index).copied().unwrap_or(false);
            if supplied.active != expected_active {
                return Err(Error::Other(format!(
                    "{label} bus {index} activation is stale: expected {expected_active}, got {}",
                    supplied.active
                )));
            }
            let expected_channels = expected.numChannels.max(0) as usize;
            if supplied.channels.len() != expected_channels {
                return Err(Error::Other(format!(
                        "{label} bus {index} channel count mismatch: expected {expected_channels}, got {}",
                        supplied.channels.len()
                    )));
            }
        }
        Ok(())
    };
    validate(
        "input",
        &buffers.inputs,
        &data.input_bus_buffers,
        &activation.audio_inputs,
    )?;
    validate(
        "output",
        &buffers.outputs,
        &data.output_bus_buffers,
        &activation.audio_outputs,
    )
}

fn validate_checked_bus_window(
    data: &Option<Box<HostProcessData>>,
    activation: &BusActivationState,
    sample_rate: f64,
    prepared_block: usize,
    buffers: &BusAudioBuffers,
) -> Result<()> {
    let frames = buffers.block_size;
    if frames == 0 || frames > i32::MAX as usize || prepared_block == 0 {
        return Err(Error::NativeEvent(NativeEventError::InvalidFrames));
    }
    if !sample_rate.is_finite() || sample_rate <= 0.0 || buffers.sample_rate != sample_rate {
        return Err(Error::NativeEvent(NativeEventError::SampleRate));
    }
    let data = data
        .as_ref()
        .ok_or(Error::NativeEvent(NativeEventError::PreparationRequired))?;
    for (supplied, expected, active) in [
        (
            &buffers.inputs,
            &data.input_bus_buffers,
            &activation.audio_inputs,
        ),
        (
            &buffers.outputs,
            &data.output_bus_buffers,
            &activation.audio_outputs,
        ),
    ] {
        if supplied.len() != expected.len() || active.len() != expected.len() {
            return Err(Error::NativeEvent(NativeEventError::AudioLayout));
        }
        for ((bus, native), active) in supplied.iter().zip(expected).zip(active) {
            if native.numChannels < 0
                || bus.active != *active
                || bus.channels.len() != native.numChannels as usize
            {
                return Err(Error::NativeEvent(NativeEventError::AudioLayout));
            }
            if bus.channels.iter().any(|channel| channel.len() != frames) {
                return Err(Error::NativeEvent(NativeEventError::InvalidFrames));
            }
        }
    }
    Ok(())
}

fn validate_checked_note_events(
    events: &[PluginEvent],
    frames: usize,
    inputs: &[EventBusActivation],
    allow_note_expressions: bool,
) -> Result<()> {
    use crate::midi::PluginEventData;
    if events.len() > MAX_QUEUED_EVENTS {
        return Err(Error::NativeEvent(NativeEventError::Capacity));
    }
    let allowed_flags = (Event_::EventFlags_::kIsLive
        | Event_::EventFlags_::kUserReserved1
        | Event_::EventFlags_::kUserReserved2) as u16;
    let mut previous = None;
    for (index, event) in events.iter().enumerate() {
        let invalid = || Error::NativeEvent(NativeEventError::InvalidEvent { index });
        if event.bus_index < 0
            || event.sample_offset < 0
            || event.sample_offset as usize >= frames
            || !event.ppq_position.is_finite()
            || event.flags & !allowed_flags != 0
        {
            return Err(invalid());
        }
        let bus = inputs.get(event.bus_index as usize).ok_or_else(invalid)?;
        if !bus.active {
            return Err(invalid());
        }
        match &event.data {
            PluginEventData::NoteOn { length, .. } if *length < 0 => return Err(invalid()),
            PluginEventData::NoteOn {
                channel,
                pitch,
                tuning,
                velocity,
                note_id,
                ..
            }
            | PluginEventData::NoteOff {
                channel,
                pitch,
                tuning,
                velocity,
                note_id,
            } => {
                // -1 IDs are standard-defined, but outside this exact-address path.
                if !(0..=15).contains(channel)
                    || *channel as usize >= bus.channel_count
                    || !(0..=127).contains(pitch)
                    || *note_id < 0
                    || !(0.0..=1.0).contains(velocity)
                    || !tuning.is_finite()
                {
                    return Err(invalid());
                }
            }
            PluginEventData::PolyPressure {
                channel,
                pitch,
                pressure,
                note_id,
            } => {
                if !(0..=15).contains(channel)
                    || *channel as usize >= bus.channel_count
                    || !(0..=127).contains(pitch)
                    || *note_id < 0
                    || !(0.0..=1.0).contains(pressure)
                {
                    return Err(invalid());
                }
            }
            PluginEventData::NoteExpressionValue {
                type_id,
                note_id,
                value,
            } => {
                if !allow_note_expressions {
                    return Err(Error::InterfaceNotConsumed(
                        crate::PluginInterface::NoteExpressionController,
                    ));
                }
                if *type_id == u32::MAX || *note_id < 0 || !(0.0..=1.0).contains(value) {
                    return Err(invalid());
                }
            }
            _ => return Err(invalid()),
        }
        if previous.is_some_and(|offset| offset > event.sample_offset) {
            return Err(Error::NativeEvent(NativeEventError::EventOrder { index }));
        }
        previous = Some(event.sample_offset);
    }
    Ok(())
}

/// Disjoint mutable DSP fields, borrowed from the sole loaded PluginImpl.
/// No controller/component lifecycle or IPlugView capability reaches this role.
struct PluginProcessFields<'a> {
    processor: &'a ComPtr<IAudioProcessor>,
    midi_mapping: &'a MidiMappingCache,
    is_active: bool,
    is_processing: bool,
    sample_rate: f64,
    block_size: usize,
    process_data: &'a mut Option<Box<HostProcessData>>,
    bus_activation: &'a BusActivationState,
    component_handler: &'a Option<ComWrapper<ComponentHandler>>,
    pending_param_changes: &'a mut Vec<ParameterChange>,
    input_events: &'a ComWrapper<HostEventList>,
    output_events: &'a ComWrapper<HostEventList>,
    chunk_events: &'a mut Vec<Option<PluginEvent>>,
    gui_param_changes_for_host: &'a Arc<Mutex<Vec<(u32, f64)>>>,
    output_param_feedback: &'a Arc<ArrayQueue<(u32, f64)>>,
    output_events_owned: &'a Arc<ArrayQueue<PluginEvent>>,
    deferred_controller_sync: &'a ArrayQueue<(u32, f64)>,
    host_app: &'a HostApplication,
}

/// Only native editor and controller fields; it never borrows DSP storage.
struct PluginEditorFields<'a> {
    controller: &'a Option<ComPtr<IEditController>>,
    component_handler: &'a Option<ComWrapper<ComponentHandler>>,
    event_inputs: &'a [EventBusActivation],
    native_editor_owner: crate::plugin::NativeEditorAttachmentOwner,
    plugin_view: &'a mut EditorAttachment,
    editor_scale_factor: &'a mut f32,
    plug_frame: &'a ComWrapper<HostPlugFrame>,
    editor_resize: &'a Arc<Mutex<Option<(i32, i32)>>>,
    deferred_controller_sync: &'a ArrayQueue<(u32, f64)>,
    output_param_feedback: &'a ArrayQueue<(u32, f64)>,
    host_app: &'a HostApplication,
    control_thread: ThreadId,
    #[cfg(target_os = "linux")]
    run_loop: &'a Arc<Mutex<RunLoopRegistry>>,
    #[cfg(target_os = "linux")]
    factory_run_loop: Option<&'a Arc<Mutex<RunLoopRegistry>>>,
}

impl PluginImpl {
    fn process_fields(&mut self) -> PluginProcessFields<'_> {
        PluginProcessFields {
            processor: &self.processor,
            midi_mapping: &self.midi_mapping_cache,
            is_active: self.is_active,
            is_processing: self.is_processing,
            sample_rate: self.sample_rate,
            block_size: self.block_size,
            process_data: &mut self.process_data,
            bus_activation: &self.bus_activation,
            component_handler: &self.component_handler,
            pending_param_changes: &mut self.pending_param_changes,
            input_events: &self.input_events,
            output_events: &self.output_events,
            chunk_events: &mut self.chunk_events,
            gui_param_changes_for_host: &self.gui_param_changes_for_host,
            output_param_feedback: &self.output_param_feedback,
            output_events_owned: &self.output_events_owned,
            deferred_controller_sync: &self.deferred_controller_sync,
            host_app: &self._host_app,
        }
    }

    fn editor_fields(&mut self) -> PluginEditorFields<'_> {
        PluginEditorFields {
            controller: &self.controller,
            component_handler: &self.component_handler,
            event_inputs: &self.bus_activation.event_inputs,
            native_editor_owner: self.native_editor_owner,
            plugin_view: &mut self.plugin_view,
            editor_scale_factor: &mut self.editor_scale_factor,
            plug_frame: &self.plug_frame,
            editor_resize: &self.editor_resize,
            deferred_controller_sync: &self.deferred_controller_sync,
            output_param_feedback: &self.output_param_feedback,
            host_app: &self._host_app,
            control_thread: self.control_thread,
            #[cfg(target_os = "linux")]
            run_loop: &self.run_loop,
            #[cfg(target_os = "linux")]
            factory_run_loop: self._module.factory_run_loop(),
        }
    }
}

fn pending_flush_event_refusal(
    error: NativeEventError,
) -> crate::plugin::PendingParameterFlushRefusal {
    use crate::plugin::PendingParameterFlushRefusal as Failure;
    match error {
        NativeEventError::StorageBusy => Failure::StorageBusy,
        NativeEventError::StoragePoisoned => Failure::StoragePoisoned,
        _ => Failure::PendingEvents,
    }
}
fn pending_flush_output_refusal(
    error: crate::error::NativeOutputError,
) -> crate::plugin::PendingParameterFlushRefusal {
    use crate::error::NativeOutputError as Error;
    use crate::plugin::PendingParameterFlushRefusal as Failure;
    match error {
        Error::Pending => Failure::ExistingOutput,
        Error::StorageBusy => Failure::StorageBusy,
        Error::StoragePoisoned => Failure::StoragePoisoned,
        Error::ParameterCapacity => Failure::StorageCapacity,
        Error::InvalidOwner
        | Error::EventOffsetOverflow
        | Error::EventOffsetOutOfBlock { .. }
        | Error::EventBusNotActive { .. }
        | Error::EventCapacity
        | Error::EventRejected
        | Error::ParameterRejected => Failure::InvalidSource,
    }
}

/// The sole FFI invocation used by both ordinary and parameter-only calls.
/// Caller-owned preparation and restoration keep their existing order.
fn invoke_native_process(processor: &ComPtr<IAudioProcessor>, data: &mut ProcessData) -> tresult {
    // SAFETY: both callers supply their validated same-owner ProcessData and
    // keep every referenced COM/context/storage owner alive for this call.
    unsafe { processor.process(data) }
}

fn collect_process_output(
    parameters: &super::automation_output::NativeParameterOutput,
    events: &HostEventList,
    feedback: &ArrayQueue<(u32, f64)>,
    emitted: &ArrayQueue<PluginEvent>,
    chunk_start: usize,
    frames: usize,
    buses: &[EventBusActivation],
    publish_parameters: bool,
    block_output: &mut Option<&mut dyn FnMut(PluginEvent) -> bool>,
) -> Result<()> {
    // Attempt both independent output collections. On error, unread owners
    // remain visible to the common processing entrance's fail-closed guard.
    let is_active_bus = |index| {
        usize::try_from(index)
            .ok()
            .and_then(|index| buses.get(index))
            .is_some_and(|bus| bus.active)
    };
    let events =
        events.collect_process_output(emitted, chunk_start, frames, is_active_bus, block_output);
    let parameters =
        parameters.collect_process_output(feedback, publish_parameters && events.is_ok());
    parameters.map_err(Error::NativeOutput)?;
    events.map_err(Error::NativeOutput)
}

impl PluginProcessFields<'_> {
    fn flush_pending_parameter_input(
        &mut self,
    ) -> Result<crate::plugin::PendingParameterFlushOutcome> {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Failure,
        };
        #[derive(Clone, Copy)]
        enum Input {
            Vector,
            Initial,
        }
        let preflight = (|| {
            if !self.is_active || !self.is_processing {
                return Err(Failure::NotProcessing);
            }
            let Some(data) = self.process_data.as_ref() else {
                return Err(Failure::InvalidContext);
            };
            let context = &data.process_context;
            if self.block_size == 0
                || !self.sample_rate.is_finite()
                || self.sample_rate <= 0.0
                || context.sampleRate != self.sample_rate
                || data.process_data.processContext != ptr::from_ref(context).cast_mut()
                || !matches!(data.process_data.symbolicSampleSize,
                    value if value == sdk_enum_i32(SymbolicSampleSizes_::kSample32)
                        || value == sdk_enum_i32(SymbolicSampleSizes_::kSample64))
                || data.process_data.inputParameterChanges
                    != data
                        .input_param_changes
                        .as_com_ref::<IParameterChanges>()
                        .unwrap()
                        .as_ptr()
                || data.process_data.outputParameterChanges != data.output_param_changes.as_ptr()
                || data.process_data.outputEvents
                    != self
                        .output_events
                        .as_com_ref::<IEventList>()
                        .unwrap()
                        .as_ptr()
                || (context.state & sdk_flag_bits::TEMPO_VALID != 0
                    && (!context.tempo.is_finite() || context.tempo <= 0.0))
                || (context.state & sdk_flag_bits::PROJECT_MUSIC_VALID != 0
                    && !context.projectTimeMusic.is_finite())
            {
                return Err(Failure::InvalidContext);
            }
            self.input_events
                .require_empty_anchored_ingress(self.chunk_events)
                .map_err(pending_flush_event_refusal)?;
            data.active_note_events
                .require_empty_for_parameter_flush()
                .map_err(pending_flush_event_refusal)?;
            data.output_param_changes
                .require_collected_output()
                .map_err(pending_flush_output_refusal)?;
            self.output_events
                .require_collected_output()
                .map_err(pending_flush_output_refusal)?;
            if self.pending_param_changes.is_empty() {
                return data
                    .input_param_changes
                    .initial_pending_flush_input(self.component_handler.as_deref())
                    .map(|initial| initial.then_some(Input::Initial));
            }
            data.input_param_changes
                .require_empty_pending_flush_input(self.component_handler.as_deref())?;
            if self.pending_param_changes.len() > MAX_PENDING_PARAM_CHANGES
                || self.pending_param_changes.iter().any(|change| {
                    change.sample_offset != 0
                        || !change.value.is_finite()
                        || !(0.0..=1.0).contains(&change.value)
                })
            {
                return Err(Failure::InvalidBatch);
            }
            data.input_param_changes
                .pending_flush_input(self.component_handler.as_deref(), None)?;
            Ok(Some(Input::Vector))
        })();
        let input = match preflight {
            Ok(None) => return Ok(Outcome::NoPending),
            Err(reason) => return Ok(Outcome::Refused(reason)),
            Ok(Some(input)) => input,
        };
        let mut candidate = match input {
            Input::Initial => None,
            Input::Vector => match PendingParameterProjection::prepare(
                self.pending_param_changes,
                MAX_PENDING_PARAM_CHANGES,
            ) {
                Ok(candidate) => Some(candidate),
                Err(reason) => return Ok(Outcome::Refused(reason)),
            },
        };
        // Allocation may have allowed a later producer to arrive. Nothing has
        // been published: recheck actual ingress and the original owners.
        let data = self.process_data.as_mut().unwrap();
        let ready = self
            .input_events
            .require_empty_anchored_ingress(self.chunk_events)
            .and_then(|()| data.active_note_events.require_empty_for_parameter_flush())
            .map_err(pending_flush_event_refusal)
            .and_then(|()| {
                data.output_param_changes
                    .require_collected_output()
                    .map_err(pending_flush_output_refusal)
            })
            .and_then(|()| {
                self.output_events
                    .require_collected_output()
                    .map_err(pending_flush_output_refusal)
            });
        if let Err(reason) = ready {
            return Ok(Outcome::Refused(reason));
        }
        if let Err(reason) = data.output_param_changes.prepare(0) {
            return Ok(Outcome::Refused(pending_flush_output_refusal(reason)));
        }
        let saved_data = data.process_data;
        let saved_context = data.process_context;
        let admitted = match input {
            Input::Vector => data
                .input_param_changes
                .pending_flush_input(self.component_handler.as_deref(), candidate.as_mut()),
            Input::Initial => match data
                .input_param_changes
                .initial_pending_flush_input(self.component_handler.as_deref())
            {
                Ok(true) => Ok(()),
                Ok(false) => Err(Failure::SourceChanged),
                Err(reason) => Err(reason),
            },
        };
        if let Err(reason) = admitted {
            return Ok(Outcome::Refused(reason));
        }
        // Publication/admission is followed only by infallible assignments and one FFI.
        // Initial input keeps the same original COM pool and points throughout.
        // No generic chunk/GUI/event routing or transport advancement is used.
        data.process_data.numSamples = 0;
        data.process_data.numInputs = 0;
        data.process_data.numOutputs = 0;
        data.process_data.inputs = ptr::null_mut();
        data.process_data.outputs = ptr::null_mut();
        data.process_data.inputEvents = ptr::null_mut();
        self.host_app.enter_data_exchange_process();
        data.output_param_changes.open();
        // SAFETY: the same stable ProcessData, context and COM owners remain
        // alive; all batch validation preceded the sole publication above.
        let native_result = invoke_native_process(self.processor, &mut data.process_data);
        data.output_param_changes.close();
        data.process_data = saved_data;
        data.process_context = saved_context;
        self.host_app.leave_data_exchange_process();
        // Native saw this batch, even on failure. Restore every pointer/context
        // and consume input once before any fallible output collection.
        self.pending_param_changes.clear();
        data.input_param_changes.clear_all();
        let output_result = collect_process_output(
            &data.output_param_changes,
            self.output_events,
            self.output_param_feedback,
            self.output_events_owned,
            0,
            0,
            &self.bus_activation.event_outputs,
            native_result == kResultOk,
            &mut None,
        );
        if native_result != kResultOk {
            return Err(Error::ProcessFailed(native_result));
        }
        output_result?;
        Ok(Outcome::Flushed)
    }

    #[allow(clippy::too_many_arguments)]
    fn process_chunk(
        &mut self,
        buffers: &mut CallerAudioBuffers<'_>,
        frame_offset: usize,
        frames: usize,
        is_last: bool,
        anchored: bool,
        active_notes: bool,
        block_output: &mut Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        let result = if let Some(data) = self.process_data.as_mut() {
            {
                // Clear output events only - input events should be preserved for processing
                self.output_events.clear();

                // VST3 allows numSamples to vary up to the maximum given to setupProcessing; the
                // caller's block may be shorter (BufferSize::Default gives variable sizes) or, if
                // it was longer, `process` has already split it into chunks of at most that
                // maximum.
                let frames = frames.min(self.block_size);
                data.output_param_changes
                    .prepare(frames)
                    .map_err(Error::NativeOutput)?;
                data.process_data.numSamples = frames as i32;

                let automation = data.automation_input.as_ref().filter(|_| frames != 0);
                let mut staged = automation.map(|input| input.begin()).transpose()?;
                if let Some(staged) = &mut staged {
                    data.input_param_changes
                        .visit_active_input(|id, offset, value| staged.push(id, offset, value))?;
                }
                let mut enqueue = |id, offset, value| {
                    if let Some(staged) = &mut staged {
                        staged.push(id, offset, value)
                    } else {
                        data.input_param_changes.enqueue(id, offset, value);
                        Ok(())
                    }
                };

                // Feed the queued parameter changes that belong to this chunk into the
                // processor's input queue, rebased to the chunk — the same routing the events
                // got in `stage_chunk_events`, so automation and MIDI stay aligned across a
                // split block.
                for pc in self.pending_param_changes.iter() {
                    if let Some(off) = chunk_offset(pc.sample_offset, frame_offset, frames, is_last)
                    {
                        enqueue(pc.id, off, pc.value)?;
                    }
                }

                // Route parameter edits the plugin's *own editor* reported via performEdit into
                // the processor too, so turning a knob in the plugin GUI affects the audio — not
                // just the host's display. (Some plugins relay editor→processor internally over
                // the component/controller connection; others rely on the host to do this. We do
                // it unconditionally; a plugin that also self-relays just gets the same value
                // twice in the same block, which is idempotent.) Drained here at offset 0 and
                // stashed for the host's display poll (get_parameter_changes).
                let gui_changes = self
                    .component_handler
                    .as_ref()
                    .and_then(|handler| handler.parameter_changes.lock().ok());
                if let Some(gui_changes) = &gui_changes {
                    for &(id, value) in gui_changes.iter() {
                        enqueue(id, 0, value)?;
                    }
                }
                let saved_parameter_input = if let Some(staged) = staged {
                    staged.publish()?;
                    let pointer = automation
                        .unwrap()
                        .as_com_ref::<IParameterChanges>()
                        .unwrap()
                        .as_ptr();
                    Some(std::mem::replace(
                        &mut data.process_data.inputParameterChanges,
                        pointer,
                    ))
                } else {
                    None
                };
                if let Some(mut gui_changes) = gui_changes {
                    if !gui_changes.is_empty() {
                        if let Ok(mut stash) = self.gui_param_changes_for_host.lock() {
                            // Both queues are reserved to the editor cap. When the consumer
                            // has not drained the stash, retain only the still-admissible prefix.
                            let room = MAX_EDITOR_FEEDBACK.saturating_sub(stash.len());
                            if room >= gui_changes.len() {
                                stash.append(&mut gui_changes);
                            } else {
                                stash.extend(gui_changes.drain(..room));
                                gui_changes.clear();
                            }
                        } else {
                            gui_changes.clear();
                        }
                    }
                }

                match buffers {
                    CallerAudioBuffers::Flat(buffers) => {
                        data.sample_buffers
                            .copy_inputs_from(&buffers.inputs, frame_offset, frames)
                    }
                    CallerAudioBuffers::Buses(buffers) => {
                        data.sample_buffers.copy_inputs_from_buses(
                            &buffers.inputs,
                            frame_offset,
                            frames,
                            &data.input_bus_buffers,
                            &self.bus_activation.audio_inputs,
                        )
                    }
                }
                data.sample_buffers.clear_outputs(frames);
                data.sample_buffers.update_input_silence_flags(
                    &mut data.input_bus_buffers,
                    &self.bus_activation.audio_inputs,
                    frames,
                );
                prepare_output_silence_flags(
                    &mut data.output_bus_buffers,
                    &self.bus_activation.audio_outputs,
                );

                // Channel pointers and process-data input/output pointers were wired once in
                // prepare_buffers (buffer addresses are stable), so there's nothing to rebuild
                // here — keeping the steady-state path allocation-free.

                // A zero-sample flush carries events/parameter queues only. The VST3 process
                // contract requires no audio buses or pointers for that call.
                let saved_audio_io = hide_audio_io_for_zero_sample(&mut data.process_data, frames);
                // Some never exposes legacy ingress. Checked input uses a real
                // retained COM owner, not a borrowed stack/slice masquerading as
                // FUnknown. Empty checked and pure-audio input use optional null.
                let saved_input_events = anchored.then(|| {
                    let pointer = if active_notes {
                        data.active_note_events
                            .as_com_ref::<IEventList>()
                            .unwrap()
                            .as_ptr()
                    } else {
                        ptr::null_mut()
                    };
                    std::mem::replace(&mut data.process_data.inputEvents, pointer)
                });
                self.host_app.enter_data_exchange_process();
                if active_notes {
                    data.active_note_events.open();
                }
                data.output_param_changes.open();
                let process_result = invoke_native_process(self.processor, &mut data.process_data);
                data.output_param_changes.close();
                if let Some(pointer) = saved_parameter_input {
                    automation.unwrap().close();
                    data.process_data.inputParameterChanges = pointer;
                }
                // Close exposure before pointer restoration/cleanup. Retained
                // references remain live COM owners but see no stale window.
                data.active_note_events.close();
                if let Some(input_events) = saved_input_events {
                    data.process_data.inputEvents = input_events;
                }
                self.host_app.leave_data_exchange_process();
                restore_process_audio_io(&mut data.process_data, saved_audio_io);

                // Everything from here to the output copy is per-block cleanup and MUST run even
                // when the plugin reported failure. Returning early instead would leave this
                // block's events and parameter changes queued, so the next block would re-deliver
                // every one of them — re-triggering held notes and growing the queues without
                // bound for as long as the plugin keeps failing.

                // Advance the transport so tempo-synced DSP (LFOs, sync'd delays/arps) sees
                // a moving playhead instead of a frozen time-0. The context describes the
                // block that was just processed; advancing here means the next block starts
                // at the new sample position.
                let advance_result = advance_process_context(
                    &mut data.process_context,
                    data.transport_tempo,
                    // Successful anchored installation and the whole-window
                    // preflight prove this prepared f64 is an exact nonzero
                    // u32 rate. Never derive the rate from plugin-writable ctx.
                    data.musical_reference
                        .map(|reference| (reference, self.sample_rate as u32)),
                    frames,
                );

                // Clear the staged input events AFTER processing, so the plugin got to see them
                // and the next chunk starts from an empty list.
                if !anchored {
                    self.input_events.clear();
                }
                // Clear the input parameter queue too, so this block's values don't
                // re-stick on the next block.
                data.input_param_changes.clear_all();

                let output_result = collect_process_output(
                    &data.output_param_changes,
                    self.output_events,
                    self.output_param_feedback,
                    self.output_events_owned,
                    frame_offset,
                    frames,
                    &self.bus_activation.event_outputs,
                    process_result == kResultOk,
                    block_output,
                );

                if process_result != kResultOk {
                    // Leave the caller's buffers as they were (the playback bridges pre-fill them
                    // with silence) rather than copying out whatever the failed call left behind.
                    Err(Error::ProcessFailed(process_result))
                } else {
                    output_result?;
                    // The entire window was checked before consumption. Still
                    // fail cleanly if native code changed a context counter;
                    // all input/feedback cleanup above must run first, and the
                    // original native failure retains priority when both fail.
                    data.active_note_events
                        .require_quiescent()
                        .map_err(Error::NativeEvent)?;
                    advance_result?;
                    // Output silence flags are optional hints. The pre-cleared
                    // samples preserve both untouched silence and any PCM written.
                    match buffers {
                        CallerAudioBuffers::Flat(buffers) => data.sample_buffers.copy_outputs_to(
                            &mut buffers.outputs,
                            frame_offset,
                            frames,
                            &data.output_bus_buffers,
                            &self.bus_activation.audio_outputs,
                        ),
                        CallerAudioBuffers::Buses(buffers) => {
                            data.sample_buffers.copy_outputs_to_buses(
                                &mut buffers.outputs,
                                frame_offset,
                                frames,
                                &data.output_bus_buffers,
                                &self.bus_activation.audio_outputs,
                            )
                        }
                    }
                    Ok(())
                }
            }
        } else {
            Err(Error::Other("Process data not initialized".to_string()))
        };

        result
    }

    fn process_chunks(
        &mut self,
        buffers: &mut CallerAudioBuffers<'_>,
        total: usize,
        checked_notes: bool,
        timeline: ProcessTempoWindow<'_>,
        active_notes: bool,
        block_output: &mut Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        let anchored = timeline.initial.is_some();
        for (offset, frames, reference) in timeline.chunks(total, self.block_size) {
            let is_last = offset + frames == total;
            let data = self
                .process_data
                .as_mut()
                .expect("preflight checked process data");
            if active_notes {
                data.active_note_events
                    .expose_chunk(offset, frames)
                    .map_err(Error::NativeEvent)?;
            } else if !anchored {
                if checked_notes {
                    self.input_events
                        .stage_checked_note_chunk(self.chunk_events, offset, frames)
                        .map_err(Error::NativeEvent)?;
                } else {
                    stage_chunk_events(
                        self.chunk_events,
                        self.input_events,
                        offset,
                        frames,
                        is_last,
                    );
                }
            }
            if let Some(reference) =
                reference.filter(|value| Some(*value) != data.musical_reference)
            {
                update_musical_context(
                    &mut data.process_context,
                    data.process_context_requirements,
                    reference,
                    self.sample_rate as u32,
                )?;
                data.musical_reference = Some(reference);
            }
            self.process_chunk(
                buffers,
                offset,
                frames,
                is_last,
                anchored,
                active_notes,
                block_output,
            )?;
        }
        Ok(())
    }

    fn process_checked_note_buffers(
        &mut self,
        buffers: &mut BusAudioBuffers,
        events: &[PluginEvent],
        changes: &[ProcessTempoChange],
        block_output: Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        if !self.is_active || !self.is_processing {
            return Err(Error::NotProcessing);
        }
        self.bus_activation
            .event_readiness
            .unwrap_or(Err(NativeEventError::PreparationRequired))
            .map_err(Error::NativeEvent)?;
        if self.component_handler.as_ref().is_some_and(|handler| {
            let flags = handler.pending_restart_flags();
            flags.io_changed() || flags.reload_component()
        }) {
            return Err(Error::NativeEvent(NativeEventError::PreparationRequired));
        }
        validate_checked_bus_window(
            self.process_data,
            self.bus_activation,
            self.sample_rate,
            self.block_size,
            buffers,
        )?;
        validate_checked_note_events(
            events,
            buffers.block_size,
            &self.bus_activation.event_inputs,
            self.host_app
                .consumes_plugin_interface(crate::PluginInterface::NoteExpressionController),
        )?;
        self.process_buffer_view_inner(
            &mut CallerAudioBuffers::Buses(buffers),
            Some(events),
            changes,
            block_output,
        )
    }

    fn process_tempo_buffers(
        &mut self,
        buffers: &mut BusAudioBuffers,
        notes: Option<&[PluginEvent]>,
        changes: &[ProcessTempoChange],
        block_output: Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        if let Some(events) = notes {
            return self.process_checked_note_buffers(buffers, events, changes, block_output);
        }
        validate_checked_bus_window(
            self.process_data,
            self.bus_activation,
            self.sample_rate,
            self.block_size,
            buffers,
        )?;
        self.process_buffer_view_inner(
            &mut CallerAudioBuffers::Buses(buffers),
            None,
            changes,
            block_output,
        )
    }

    fn process_buffer_view(&mut self, buffers: &mut CallerAudioBuffers<'_>) -> Result<()> {
        self.process_buffer_view_inner(buffers, None, &[], None)
    }

    fn process_buffer_view_inner(
        &mut self,
        buffers: &mut CallerAudioBuffers<'_>,
        notes: Option<&[PluginEvent]>,
        changes: &[ProcessTempoChange],
        mut block_output: Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        if !self.is_active || !self.is_processing {
            return Err(Error::NotProcessing);
        }

        let total = buffers.frame_count(self.block_size);
        let data = self
            .process_data
            .as_ref()
            .ok_or_else(|| Error::Other("Process data not initialized".to_owned()))?;
        checked_process_sample_end(&data.process_context, total)?;
        let timeline = ProcessTempoWindow::new(data.musical_reference, changes, total)?;
        preflight_musical_window(
            &data.process_context,
            timeline,
            self.sample_rate,
            total,
            self.block_size,
        )?;
        // A consumed fault also blocks later None calls, which must not
        // allocate/replay around a still-retained active owner.
        data.active_note_events
            .require_quiescent()
            .map_err(Error::NativeEvent)?;
        // Preserve the pure window/owner checks' existing error priority.
        // Uncollected output still refuses every entry before input consumption.
        data.output_param_changes
            .require_collected_output()
            .map_err(Error::NativeOutput)?;
        self.output_events
            .require_collected_output()
            .map_err(Error::NativeOutput)?;
        let anchored = timeline.initial.is_some();
        let active_notes = anchored && notes.is_some_and(|events| !events.is_empty());
        if anchored {
            self.input_events
                .require_empty_anchored_ingress(self.chunk_events)
                .map_err(Error::NativeEvent)?;
            if active_notes {
                let start = data.process_context.projectTimeSamples;
                let rate = self.sample_rate as u32;
                data.active_note_events
                    .begin(self.chunk_events, notes.unwrap(), |offset| {
                        let sample = start.checked_add(i64::from(offset))?;
                        timeline
                            .reference_at(u32::try_from(offset).ok()?)?
                            .quarter_notes_at(sample, rate)
                            .ok()
                    })
                    .map_err(Error::NativeEvent)?;
            }
        }
        let _denormal = crate::internal::denormal::DenormalGuard::new();
        if !anchored {
            if let Some(notes) = notes {
                // All fallible scalar/layout checks finished. This admission checks
                // both original capacities and absence of legacy input before mutation.
                self.input_events
                    .begin_checked_note_batch(self.chunk_events, notes)
                    .map_err(Error::NativeEvent)?;
            } else {
                self.input_events.take_into_slots(self.chunk_events);
            }
        }

        let result = if total == 0 {
            if !anchored {
                stage_chunk_events(self.chunk_events, self.input_events, 0, 0, true);
            }
            self.process_chunk(
                buffers,
                0,
                0,
                true,
                anchored,
                active_notes,
                &mut block_output,
            )
        } else {
            self.process_chunks(
                buffers,
                total,
                notes.is_some(),
                timeline,
                active_notes,
                &mut block_output,
            )
        };
        let cleanup = if active_notes {
            self.process_data
                .as_ref()
                .unwrap()
                .active_note_events
                .finish(self.chunk_events)
                .map_err(Error::NativeEvent)
        } else {
            Ok(())
        };
        if !anchored {
            if notes.is_some() {
                // Consumption has begun; no future call may replay remaining chunks,
                // including when the second native call or input-list staging failed.
                self.input_events.clear_consumed_note_events();
            }
            self.chunk_events.clear();
        }
        self.pending_param_changes.clear();
        // Cleanup ran even after failure; the original native/advance error wins.
        result.and(cleanup)
    }

    fn set_signal_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
    ) -> Result<()> {
        if !self.is_processing {
            return Err(Error::NotProcessing);
        }
        if context.sample_rate == 0 || f64::from(context.sample_rate) != self.sample_rate {
            return Err(Error::InvalidParameter(
                "signal timeline rate differs from prepared processing".to_string(),
            ));
        }
        let data = self.process_data.as_mut().ok_or(Error::NotProcessing)?;
        // Assignment keeps the SDK pointer to this field stable. This adapter
        // owns no second timeline: optional author facts are unavailable here.
        data.process_context = unsafe { std::mem::zeroed() };
        data.process_context.sampleRate = f64::from(context.sample_rate);
        data.process_context.projectTimeSamples = context.sample_position;
        data.process_context.state =
            process_context_state(data.process_context_requirements, false, 0);
        data.musical_reference = None;
        Ok(())
    }

    fn install_process_cycle(&mut self, music: Option<[f64; 2]>) -> Result<()> {
        if !self.is_processing {
            return Err(Error::NotProcessing);
        }
        let data = self.process_data.as_mut().ok_or(Error::NotProcessing)?;
        update_cycle_context(
            &mut data.process_context,
            data.process_context_requirements,
            music,
        )
    }

    #[allow(clippy::unnecessary_cast)]
    fn install_musical_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
        reference: crate::audio::ProcessMusicalReference,
    ) -> Result<()> {
        if !self.is_processing {
            return Err(Error::NotProcessing);
        }
        if context.sample_rate == 0 || f64::from(context.sample_rate) != self.sample_rate {
            return Err(Error::MusicalTime(MusicalTimeError::SampleRate));
        }
        let data = self.process_data.as_mut().ok_or(Error::NotProcessing)?;
        // All validation/projection precedes publication. The assignment keeps
        // the ProcessData pointer to this same retained field stable.
        let mut next: ProcessContext = unsafe { std::mem::zeroed() };
        next.sampleRate = f64::from(context.sample_rate);
        next.projectTimeSamples = context.sample_position;
        update_musical_context(
            &mut next,
            data.process_context_requirements,
            reference,
            context.sample_rate,
        )?;
        data.process_context = next;
        data.musical_reference = Some(reference);
        Ok(())
    }
}

impl PluginEditorFields<'_> {
    fn open_editor(&mut self, parent: *mut std::ffi::c_void) -> Result<()> {
        if self.plugin_view.is_present() {
            return Err(Error::Other("Editor already open".to_string()));
        }
        if parent.is_null() {
            return Err(Error::Other(
                "editor parent window handle is null".to_string(),
            ));
        }

        if let Some(ref controller) = self.controller {
            unsafe {
                // Create editor view
                let view_type = c"editor".as_ptr();
                let view_ptr = controller.createView(view_type);
                if view_ptr.is_null() {
                    return Err(Error::EditorUnavailable);
                }

                let view = ComPtr::<IPlugView>::from_raw(view_ptr)
                    .ok_or_else(|| Error::Other("Failed to wrap view".to_string()))?;

                // Get view size
                let mut view_rect = ViewRect {
                    left: 0,
                    top: 0,
                    right: 400,
                    bottom: 300,
                };

                if view.getSize(&mut view_rect) != kResultOk {
                    return Err(Error::Other("Failed to get view size".to_string()));
                }
                view_rect_size(&view_rect)?;

                // Hand the plugin an IPlugFrame (before attach, per the SDK) so it can
                // request host-side resizes; requests land in `editor_resize`.
                let frame = self.plug_frame.to_com_ptr::<IPlugFrame>().ok_or_else(|| {
                    Error::Other("Failed to create editor plug frame".to_string())
                })?;
                let frame_result = view.setFrame(frame.as_ptr());
                if frame_result != kResultOk && frame_result != kResultTrue {
                    return Err(Error::Other(format!(
                        "Plugin rejected editor plug frame: {frame_result:#x}"
                    )));
                }

                // Offer the current scale factor, but never let the answer decide whether the
                // editor opens: a view that declines simply renders at its own scale.
                let _ = set_view_scale_factor(&view, *self.editor_scale_factor);

                // Platform-specific attachment
                #[cfg(target_os = "macos")]
                let platform_type = kPlatformTypeNSView;
                #[cfg(target_os = "windows")]
                let platform_type = kPlatformTypeHWND;
                #[cfg(target_os = "linux")]
                let platform_type = kPlatformTypeX11EmbedWindowID;
                #[cfg(target_os = "android")]
                {
                    self.plugin_view.clear_unattached_frame(view)?;
                    return Err(Error::Other(
                        "embedded VST3 editors are not supported on Android".to_string(),
                    ));
                }

                // Check platform support
                #[cfg(not(target_os = "android"))]
                if view.isPlatformTypeSupported(platform_type) != kResultOk {
                    self.plugin_view.clear_unattached_frame(view)?;
                    return Err(Error::EditorPlatformUnsupported);
                }

                // Attach to parent window
                #[cfg(not(target_os = "android"))]
                let attach_result = view.attached(parent, platform_type);
                #[cfg(not(target_os = "android"))]
                if attach_result != kResultOk {
                    self.plugin_view.clear_unattached_frame(view)?;
                    return Err(Error::Other(format!(
                        "Failed to attach view: {:#x}",
                        attach_result
                    )));
                }

                #[cfg(not(target_os = "android"))]
                {
                    *self.plugin_view = EditorAttachment::Attached(view);
                    Ok(())
                }
            }
        } else {
            Err(Error::EditorUnavailable)
        }
    }

    fn close_editor(&mut self) -> Result<()> {
        let result = self.plugin_view.detach();
        // Remove callbacks only after the view has actually accepted removed.
        // On unknown removal it still owns its host frame and registrations.
        #[cfg(target_os = "linux")]
        if self.plugin_view.removal_complete() {
            let retired = {
                let mut registry = self.run_loop.lock().map_err(|_| {
                    Error::Other("editor run-loop state is poisoned during removal".to_string())
                })?;
                registry.take_retired()
            };
            drop(retired);
        }
        result
    }

    fn resize_editor(&mut self, width: i32, height: i32) -> Result<(i32, i32)> {
        if width <= 0 || height <= 0 {
            return Err(Error::Other(
                "editor dimensions must be greater than zero".to_string(),
            ));
        }
        let view = self
            .plugin_view
            .live_view()?
            .ok_or_else(|| Error::Other("Plugin editor is not open".to_string()))?;

        unsafe {
            if view.canResize() != kResultTrue {
                let mut current = ViewRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                };
                if view.getSize(&mut current) != kResultOk {
                    return Err(Error::Other(
                        "Plugin editor is fixed-size and its size could not be queried".to_string(),
                    ));
                }
                return view_rect_size(&current);
            }

            let mut requested = ViewRect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            // The view constrains `requested` in place. `kResultFalse` means it left the rect
            // alone (nothing to constrain, or it wants a different size than asked for) — a
            // refusal to adapt, not a broken call — so take whatever rect it ended up with and
            // only reject result codes that mean the call itself failed.
            let constraint_result = view.checkSizeConstraint(&mut requested);
            let constrained = constraint_result == kResultOk
                || constraint_result == kResultTrue
                || constraint_result == kResultFalse
                || constraint_result == kNotImplemented;
            if !constrained {
                return Err(Error::Other(format!(
                    "Plugin failed to check the editor size constraint: {constraint_result:#x}"
                )));
            }
            let accepted = view_rect_size(&requested)?;

            // The SDK calls onSize only when the size actually changes; re-sending the current
            // one makes VSTGUI-based editors rebuild their frame for nothing.
            let mut current = ViewRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if view.getSize(&mut current) == kResultOk
                && view_rect_size(&current).ok() == Some(accepted)
            {
                return Ok(accepted);
            }

            let resize_result = view.onSize(&mut requested);
            if resize_result != kResultOk && resize_result != kResultTrue {
                return Err(Error::Other(format!(
                    "Plugin rejected editor resize: {resize_result:#x}"
                )));
            }
            Ok(accepted)
        }
    }

    fn set_editor_scale_factor(&mut self, factor: f32) -> Result<bool> {
        if !factor.is_finite() || factor <= 0.0 {
            return Err(Error::Other(
                "editor scale factor must be finite and greater than zero".to_string(),
            ));
        }
        let supported = match self.plugin_view.live_view()? {
            Some(view) => unsafe { set_view_scale_factor(view, factor)? },
            None => false,
        };
        *self.editor_scale_factor = factor;
        Ok(supported)
    }

    #[cfg(target_os = "linux")]
    fn service_run_loop(&mut self) -> Result<()> {
        if let Some(registry) = self.factory_run_loop {
            super::run_loop::service(registry)?;
        }
        super::run_loop::service(self.run_loop)
    }
}

fn has_editor_view(
    info_has_gui: bool,
    plugin_view: &EditorAttachment,
    controller: &Option<ComPtr<IEditController>>,
) -> bool {
    // An attached view is proof enough. Some plugins allow one live view.
    info_has_gui || plugin_view.is_present() || probe_editor_view(controller)
}

fn probe_editor_view(controller: &Option<ComPtr<IEditController>>) -> bool {
    let Some(controller) = controller else {
        return false;
    };
    // SAFETY: The live controller is owned on its native control thread. A
    // returned view carries one reference, with no attached/removed pair yet.
    unsafe { ComPtr::<IPlugView>::from_raw(controller.createView(c"editor".as_ptr())).is_some() }
}

fn query_editor_size(
    plugin_view: &EditorAttachment,
    controller: &Option<ComPtr<IEditController>>,
) -> Result<(i32, i32)> {
    if let Some(view) = plugin_view.live_view()? {
        unsafe {
            let mut view_rect = ViewRect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if view.getSize(&mut view_rect) != kResultOk {
                return Err(Error::Other("Failed to query open editor size".to_string()));
            }
            return view_rect_size(&view_rect);
        }
    }

    if let Some(ref controller) = controller {
        unsafe {
            // Create a temporary view to get size
            let view_type = c"editor".as_ptr();
            let view_ptr = controller.createView(view_type);
            if view_ptr.is_null() {
                return Err(Error::EditorUnavailable);
            }

            let view = ComPtr::<IPlugView>::from_raw(view_ptr)
                .ok_or_else(|| Error::Other("Failed to wrap plug view".to_string()))?;

            // Get view size
            let mut view_rect = ViewRect {
                left: 0,
                top: 0,
                right: 400,
                bottom: 300,
            };

            let result = view.getSize(&mut view_rect);

            // Released when `view` drops; do not call `removed()` — it pairs with
            // `attached()`, which this probe never calls.

            if result == kResultOk {
                view_rect_size(&view_rect)
            } else {
                Ok((800, 600)) // Default size
            }
        }
    } else {
        Err(Error::EditorUnavailable)
    }
}

fn can_resize_editor(
    plugin_view: &EditorAttachment,
    controller: &Option<ComPtr<IEditController>>,
) -> bool {
    unsafe {
        let Ok(view) = plugin_view.live_view() else {
            return false;
        };
        if let Some(view) = view {
            return view.canResize() == kResultTrue;
        }

        let Some(controller) = controller.as_ref() else {
            return false;
        };
        let view_ptr = controller.createView(c"editor".as_ptr());
        let Some(view) = ComPtr::<IPlugView>::from_raw(view_ptr) else {
            return false;
        };
        view.canResize() == kResultTrue
    }
}

impl PluginEditorFields<'_> {
    fn ensure_control_thread(&self) -> Result<()> {
        if thread::current().id() == self.control_thread {
            Ok(())
        } else {
            Err(Error::Other(
                "native editor control must run on its initializing thread".to_string(),
            ))
        }
    }
}

impl crate::plugin::PluginEditorRole for PluginEditorFields<'_> {
    fn attachment_owner(&self) -> Result<crate::plugin::NativeEditorAttachmentOwner> {
        self.ensure_control_thread()?;
        Ok(self.native_editor_owner)
    }
    fn note_expression_revision(&self) -> Result<Option<u64>> {
        self.ensure_control_thread()?;
        Ok(self
            .component_handler
            .as_ref()
            .map(|handler| handler.note_expression_revision()))
    }
    fn retain_note_expression_restart(&self, revision: u64) -> Result<bool> {
        self.ensure_control_thread()?;
        Ok(self
            .component_handler
            .as_ref()
            .is_some_and(|handler| handler.retain_note_expression_restart(revision)))
    }
    fn note_expressions(
        &self,
        bus: i32,
        channel: i16,
    ) -> Result<Vec<crate::midi::NoteExpressionInfo>> {
        self.ensure_control_thread()?;
        self.host_app
            .require_plugin_interface(crate::PluginInterface::NoteExpressionController)?;
        query_note_expressions(
            self.controller.as_ref(),
            self.component_handler.as_ref(),
            self.event_inputs,
            bus,
            channel,
        )
    }
    fn open_editor(&mut self, parent: *mut std::ffi::c_void) -> Result<()> {
        self.ensure_control_thread()?;
        PluginEditorFields::open_editor(self, parent)
    }
    fn close_editor(&mut self) -> Result<()> {
        self.ensure_control_thread()?;
        PluginEditorFields::close_editor(self)
    }
    fn editor_size(&self) -> Result<(i32, i32)> {
        self.ensure_control_thread()?;
        query_editor_size(self.plugin_view, self.controller)
    }
    fn editor_can_resize(&self) -> Result<bool> {
        self.ensure_control_thread()?;
        Ok(can_resize_editor(self.plugin_view, self.controller))
    }
    fn resize_editor(&mut self, width: i32, height: i32) -> Result<(i32, i32)> {
        self.ensure_control_thread()?;
        PluginEditorFields::resize_editor(self, width, height)
    }
    fn set_editor_scale_factor(&mut self, factor: f32) -> Result<bool> {
        self.ensure_control_thread()?;
        PluginEditorFields::set_editor_scale_factor(self, factor)
    }
    fn editor_event_source_status(&self) -> Result<crate::plugin::NativeEditorEventSourceStatus> {
        self.ensure_control_thread()?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.editor_event_source_status())
    }

    fn take_editor_events(&mut self) -> Result<crate::plugin::NativeEditorEventDrain> {
        self.ensure_control_thread()?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.take_editor_events())
    }
    fn pending_restart_cohort(&self) -> Result<Option<crate::plugin::RestartCohort>> {
        self.ensure_control_thread()?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(Some(handler.pending_restart_cohort()))
    }
    fn take_restart_flags(&mut self) -> Result<crate::plugin::RestartFlags> {
        self.ensure_control_thread()?;
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        Ok(handler.take_restart_flags())
    }
    fn service_controller(&mut self) -> Result<()> {
        self.ensure_control_thread()?;
        service_controller_parameter_prefix(self.controller, self.deferred_controller_sync);
        if self
            .host_app
            .consumes_plugin_interface(crate::PluginInterface::UnitInfo)
        {
            if let Some(handler) = self
                .component_handler
                .as_ref()
                .filter(|handler| !handler.program_routes_observed())
            {
                if let Err(error) =
                    program_routing::refresh(handler, self.controller.as_ref(), self.event_inputs)
                {
                    log::warn!("VST3 program routing observation failed: {error}");
                }
            }
        }
        self.host_app.service_main_thread_data_exchange();
        Ok(())
    }
    fn service_output_parameter_feedback(&mut self) -> Result<()> {
        self.ensure_control_thread()?;
        // Display feedback needs the latest value per ID, not each intermediate
        // point from every DSP block since the last main-thread turn.
        let mut values = std::collections::BTreeMap::new();
        for (id, value) in crate::plugin::queued_output_prefix(self.output_param_feedback) {
            if value.is_finite() && (0.0..=1.0).contains(&value) {
                values.insert(id, value);
            }
        }
        for (id, value) in values {
            apply_controller_value(self.controller, id, value);
        }
        Ok(())
    }
    fn acknowledge_observed_unit_notifications(&self) -> Result<()> {
        self.ensure_control_thread()?;
        if let Some(handler) = self.component_handler.as_ref() {
            handler.acknowledge_observed_unit_notifications();
        }
        Ok(())
    }
    fn pending_controller_parameter_input(&self) -> Result<bool> {
        self.ensure_control_thread()?;
        Ok(!self.deferred_controller_sync.is_empty())
    }
    fn project_controller_parameter(
        &mut self,
        id: u32,
        normalized: f64,
        requires_host_editing: bool,
    ) -> Result<()> {
        self.ensure_control_thread()?;
        if !normalized.is_finite() || !(0.0..=1.0).contains(&normalized) {
            return Err(Error::InvalidParameter(
                "invalid controller projection value".to_owned(),
            ));
        }
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::Other(
                "controller synchronization is pending".to_owned(),
            ));
        }
        let controller = self
            .controller
            .as_ref()
            .ok_or_else(|| Error::InterfaceError("No controller available".to_owned()))?;
        let editing = requires_host_editing
            .then(|| controller.cast::<IEditControllerHostEditing>())
            .flatten();
        // SAFETY: this same initialized controller is exclusively borrowed on
        // its control thread. Every successful begin is paired with end even
        // when set refuses; no DSP storage or callback source is drained here.
        unsafe {
            if let Some(editing) = editing.as_ref() {
                let begin = PluginImpl::check_controller_result(
                    editing.beginEditFromHost(id),
                    "IEditControllerHostEditing::beginEditFromHost",
                );
                begin?;
            }
            let set = PluginImpl::check_controller_result(
                controller.setParamNormalized(id, normalized),
                "IEditController::setParamNormalized",
            );
            let end = editing
                .as_ref()
                .map(|editing| {
                    PluginImpl::check_controller_result(
                        editing.endEditFromHost(id),
                        "IEditControllerHostEditing::endEditFromHost",
                    )
                })
                .transpose();
            set?;
            end?;
        }
        Ok(())
    }
    fn visit_controller_parameter_presentations_bounded(
        &self,
        maximum: usize,
        selected_ids: &[u32],
        frame: &mut crate::controller_parameters::ControllerParameterPresentationFrame,
        visitor: &mut dyn FnMut(
            usize,
            crate::controller_parameters::ControllerParameterPresentationRef<'_>,
        ) -> Result<()>,
    ) -> Result<usize> {
        self.ensure_control_thread()?;
        if selected_ids.len() > maximum
            || selected_ids
                .iter()
                .enumerate()
                .any(|(index, id)| selected_ids[..index].contains(id))
        {
            return Err(Error::InvalidParameter(
                "invalid presentation selection".to_owned(),
            ));
        }
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::Other(
                "deferred controller synchronization is pending".to_owned(),
            ));
        }
        let controller = self
            .controller
            .as_ref()
            .ok_or_else(|| Error::InterfaceError("No controller available".to_owned()))?;
        // SAFETY: owner-thread verification precedes all calls. Native outputs
        // address the caller's fixed frame; no pointer survives a single visit.
        unsafe {
            let raw_count = controller.getParameterCount();
            let count = usize::try_from(raw_count).map_err(|_| {
                Error::InvalidParameter("negative native parameter count".to_owned())
            })?;
            if count > maximum || count < selected_ids.len() {
                return Err(Error::InvalidParameter(
                    "native parameter census exceeds presentation bounds".to_owned(),
                ));
            }
            let mut visited = 0;
            for index in 0..raw_count {
                *frame =
                    crate::controller_parameters::ControllerParameterPresentationFrame::default();
                if controller.getParameterInfo(index, &mut frame.parameter.info) != kResultOk {
                    return Err(Error::InvalidParameter(
                        "native parameter metadata query refused".to_owned(),
                    ));
                }
                let id = frame.parameter.info.id;
                if !selected_ids.contains(&id) {
                    continue;
                }
                frame.parameter.value = controller.getParamNormalized(id);
                if !frame.parameter.value.is_finite()
                    || !(0.0..=1.0).contains(&frame.parameter.value)
                {
                    return Err(Error::InvalidParameter(
                        "native normalized parameter value is invalid".to_owned(),
                    ));
                }
                frame.plain = controller.normalizedParamToPlain(id, frame.parameter.value);
                frame.display_available =
                    controller.getParamStringByValue(id, frame.parameter.value, &mut frame.display)
                        == kResultOk;
                visitor(index as usize, frame.observation())?;
                visited += 1;
            }
            if !self.deferred_controller_sync.is_empty() {
                return Err(Error::Other(
                    "controller synchronization arrived during presentation".to_owned(),
                ));
            }
            if visited != selected_ids.len() {
                return Err(Error::InvalidParameter(
                    "selected presentation identity is missing or repeated".to_owned(),
                ));
            }
            Ok(count)
        }
    }
    fn parameter(&self, id: u32) -> Result<f64> {
        self.ensure_control_thread()?;
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::NativeParameter(
                NativeParameterError::ControllerPending,
            ));
        }
        let controller = self
            .controller
            .as_ref()
            .ok_or_else(|| Error::InterfaceError("No controller available".to_string()))?;
        let value = unsafe { controller.getParamNormalized(id) };
        if !self.deferred_controller_sync.is_empty() {
            return Err(Error::NativeParameter(
                NativeParameterError::ControllerPending,
            ));
        }
        Ok(value)
    }
    fn take_editor_resize_request(&self) -> Result<Option<(i32, i32)>> {
        self.ensure_control_thread()?;
        self.editor_resize
            .lock()
            .map(|mut requested| requested.take())
            .map_err(|_| Error::Other("editor resize slot is poisoned".to_string()))
    }
    fn service_run_loop(&mut self) -> Result<()> {
        self.ensure_control_thread()?;
        #[cfg(target_os = "linux")]
        PluginEditorFields::service_run_loop(self)?;
        Ok(())
    }
}

impl crate::plugin::PluginProcessingRole for PluginProcessFields<'_> {
    fn program_change_routes(&self) -> Result<crate::plugin::ProgramChangeRoutes> {
        self.host_app
            .require_plugin_interface(crate::PluginInterface::UnitInfo)?;
        self.component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".into()))?
            .snapshot_program_routes()
    }
    fn checked_midi_cc_to_parameter(&self, bus: i32, channel: i16, cc: u16) -> Result<Option<u32>> {
        self.host_app
            .require_plugin_interface(crate::PluginInterface::MidiMapping)?;
        Ok(self.midi_mapping.get(bus, channel, cc))
    }
    fn note_expression_revision(&self) -> Option<u64> {
        self.component_handler
            .as_ref()
            .map(|handler| handler.note_expression_revision())
            .filter(|&revision| revision != u64::MAX)
    }
    fn try_controller_source_snapshot(
        &self,
    ) -> Result<Option<crate::plugin::NativeControllerSourceSnapshot>> {
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_owned()))?;
        Ok(handler.try_editor_event_source_status()?.map(|source| {
            crate::plugin::NativeControllerSourceSnapshot {
                source,
                controller_sync_pending: !self.deferred_controller_sync.is_empty(),
            }
        }))
    }
    fn pending_restart_cohort(&self) -> Option<crate::plugin::RestartCohort> {
        self.component_handler
            .as_ref()
            .map(|handler| handler.pending_restart_cohort())
    }
    fn set_process_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
    ) -> Result<()> {
        self.set_signal_timeline_context(context)
    }
    fn set_process_musical_timeline_context(
        &mut self,
        context: crate::audio::ProcessTimelineContext,
        reference: crate::audio::ProcessMusicalReference,
    ) -> Result<()> {
        self.install_musical_timeline_context(context, reference)
    }
    fn set_process_playing(&mut self, playing: bool) -> Result<()> {
        if !self.is_processing {
            return Err(Error::NotProcessing);
        }
        let data = self.process_data.as_mut().ok_or(Error::NotProcessing)?;
        // Only borrowed processing storage is mutated. No second saved playing
        // state or full-owner/controller borrow is required by this role.
        data.process_context.state = process_context_state(
            data.process_context_requirements,
            playing,
            data.process_context.state,
        );
        Ok(())
    }
    fn set_process_cycle(&mut self, music: Option<[f64; 2]>) -> Result<()> {
        self.install_process_cycle(music)
    }
    fn queue_parameter_at(&mut self, id: u32, value: f64, sample_offset: i32) -> Result<()> {
        let change = admit_parameter_change(
            self.pending_param_changes.len(),
            self.pending_param_changes.capacity(),
            id,
            value,
            sample_offset,
        )?;
        self.deferred_controller_sync
            .push((id, value))
            .map_err(|_| Error::NativeParameter(NativeParameterError::ControllerCapacity))?;
        self.pending_param_changes.push(change);
        Ok(())
    }
    fn flush_pending_parameter_changes(
        &mut self,
    ) -> Result<crate::plugin::PendingParameterFlushOutcome> {
        self.flush_pending_parameter_input()
    }

    fn queue_unconsumed_editor_values(&mut self) -> Result<bool> {
        if !self.pending_param_changes.is_empty() {
            return Err(Error::Other(
                "unconsumed editor replay cannot replace an already staged parameter queue"
                    .to_string(),
            ));
        }
        let handler = self
            .component_handler
            .as_ref()
            .ok_or_else(|| Error::Other("component handler is unavailable".to_string()))?;
        let values = &mut self.pending_param_changes;
        let capacity = values.capacity().min(MAX_PENDING_PARAM_CHANGES);
        let accepted = handler.visit_unconsumed_editor_values(|id, value| {
            if values.len() >= capacity {
                return false;
            }
            values.push(ParameterChange {
                id,
                value,
                sample_offset: 0,
            });
            true
        });
        if !accepted {
            // No native process occurred. Refuse the whole incomplete source,
            // never process a silently truncated value prefix.
            values.clear();
            return Ok(false);
        }
        Ok(true)
    }
    fn process_bus_audio(&mut self, buffers: &mut BusAudioBuffers) -> Result<()> {
        validate_process_bus_buffers(self.process_data, self.bus_activation, buffers)?;
        self.process_buffer_view(&mut CallerAudioBuffers::Buses(buffers))
    }
    fn process_bus_audio_with_note_events(
        &mut self,
        buffers: &mut BusAudioBuffers,
        events: &[PluginEvent],
    ) -> Result<()> {
        self.process_checked_note_buffers(buffers, events, &[], None)
    }

    fn process_bus_audio_with_tempo_changes(
        &mut self,
        buffers: &mut BusAudioBuffers,
        notes: Option<&[PluginEvent]>,
        changes: &[ProcessTempoChange],
        output: Option<&mut dyn FnMut(PluginEvent) -> bool>,
    ) -> Result<()> {
        self.process_tempo_buffers(buffers, notes, changes, output)
    }
}

#[cfg(test)]
mod editor_detach_failure_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
    use vst3::Class;

    struct DetachProbe {
        attached: AtomicBool,
        removal_result: Arc<AtomicI32>,
        frame_result: Arc<AtomicI32>,
        removals: Arc<AtomicUsize>,
        frame_clears: Arc<AtomicUsize>,
    }

    impl Class for DetachProbe {
        type Interfaces = (IPlugView,);
    }
    impl IPlugViewTrait for DetachProbe {
        unsafe fn isPlatformTypeSupported(&self, _kind: FIDString) -> tresult {
            kResultOk
        }
        unsafe fn attached(&self, _parent: *mut std::ffi::c_void, _kind: FIDString) -> tresult {
            self.attached.store(true, Ordering::SeqCst);
            kResultOk
        }
        unsafe fn removed(&self) -> tresult {
            assert!(
                self.attached.load(Ordering::SeqCst),
                "removed requires a still attached view"
            );
            self.removals.fetch_add(1, Ordering::SeqCst);
            let result = self.removal_result.load(Ordering::SeqCst);
            if result == kResultOk || result == kResultTrue {
                self.attached.store(false, Ordering::SeqCst);
            }
            result
        }
        unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
            if frame.is_null() {
                self.frame_clears.fetch_add(1, Ordering::SeqCst);
                self.frame_result.load(Ordering::SeqCst)
            } else {
                kResultOk
            }
        }
        unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
            unsafe {
                *size = ViewRect {
                    left: 0,
                    top: 0,
                    right: 640,
                    bottom: 480,
                };
            }
            kResultOk
        }
        unsafe fn onWheel(&self, _distance: f32) -> tresult {
            kResultOk
        }
        unsafe fn onKeyDown(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultOk
        }
        unsafe fn onKeyUp(&self, _key: char16, _code: int16, _modifiers: int16) -> tresult {
            kResultOk
        }
        unsafe fn onSize(&self, _size: *mut ViewRect) -> tresult {
            kResultOk
        }
        unsafe fn onFocus(&self, _state: TBool) -> tresult {
            kResultOk
        }
        unsafe fn canResize(&self) -> tresult {
            kResultTrue
        }
        unsafe fn checkSizeConstraint(&self, _size: *mut ViewRect) -> tresult {
            kResultOk
        }
    }

    /// This is the real private close implementation with a native ABI view
    /// probe, not a physical HWND/module-load test. Seed attachment is paired
    /// through the actual IPlugView callback before closing it.
    struct Fixture {
        controller: Option<ComPtr<IEditController>>,
        handler: Option<ComWrapper<ComponentHandler>>,
        view: EditorAttachment,
        native_editor_owner: crate::plugin::NativeEditorAttachmentOwner,
        scale: f32,
        frame: ComWrapper<HostPlugFrame>,
        resize: Arc<Mutex<Option<(i32, i32)>>>,
        deferred: ArrayQueue<(u32, f64)>,
        output_feedback: ArrayQueue<(u32, f64)>,
        host: HostApplication,
        #[cfg(target_os = "linux")]
        run_loop: Arc<Mutex<RunLoopRegistry>>,
        removal_result: Arc<AtomicI32>,
        frame_result: Arc<AtomicI32>,
        removals: Arc<AtomicUsize>,
        frame_clears: Arc<AtomicUsize>,
    }

    impl Fixture {
        fn new(removal: tresult, clear: tresult) -> Self {
            let removal_result = Arc::new(AtomicI32::new(removal));
            let frame_result = Arc::new(AtomicI32::new(clear));
            let removals = Arc::new(AtomicUsize::new(0));
            let frame_clears = Arc::new(AtomicUsize::new(0));
            let resize = Arc::new(Mutex::new(None));
            #[cfg(target_os = "linux")]
            let run_loop = Arc::new(Mutex::new(RunLoopRegistry::new()));
            #[cfg(target_os = "linux")]
            let frame = create_host_plug_frame(Arc::clone(&resize), Arc::clone(&run_loop));
            #[cfg(not(target_os = "linux"))]
            let frame = create_host_plug_frame(Arc::clone(&resize));
            let probe = ComWrapper::new(DetachProbe {
                attached: AtomicBool::new(false),
                removal_result: Arc::clone(&removal_result),
                frame_result: Arc::clone(&frame_result),
                removals: Arc::clone(&removals),
                frame_clears: Arc::clone(&frame_clears),
            });
            let view = probe.to_com_ptr::<IPlugView>().expect("view interface");
            let frame_ptr = frame.to_com_ptr::<IPlugFrame>().expect("frame interface");
            let mut mock_parent = 0_u8;
            unsafe {
                assert_eq!(view.setFrame(frame_ptr.as_ptr()), kResultOk);
                assert_eq!(
                    view.attached((&mut mock_parent as *mut u8).cast(), c"probe".as_ptr()),
                    kResultOk
                );
            }
            Self {
                controller: None,
                handler: None,
                view: EditorAttachment::Attached(view),
                native_editor_owner: crate::plugin::NativeEditorAttachmentOwner::issue()
                    .expect("native fixture owner"),
                scale: 1.0,
                frame,
                resize,
                deferred: ArrayQueue::new(4),
                output_feedback: ArrayQueue::new(4),
                host: HostApplication::default(),
                #[cfg(target_os = "linux")]
                run_loop,
                removal_result,
                frame_result,
                removals,
                frame_clears,
            }
        }
        fn fields(&mut self) -> PluginEditorFields<'_> {
            PluginEditorFields {
                controller: &self.controller,
                component_handler: &self.handler,
                event_inputs: &[],
                native_editor_owner: self.native_editor_owner,
                plugin_view: &mut self.view,
                editor_scale_factor: &mut self.scale,
                plug_frame: &self.frame,
                editor_resize: &self.resize,
                deferred_controller_sync: &self.deferred,
                output_param_feedback: &self.output_feedback,
                host_app: &self.host,
                control_thread: thread::current().id(),
                #[cfg(target_os = "linux")]
                run_loop: &self.run_loop,
                #[cfg(target_os = "linux")]
                factory_run_loop: None,
            }
        }
        fn close(&mut self) -> Result<()> {
            self.fields().close_editor()
        }
    }

    #[cfg(target_os = "linux")]
    mod run_loop_snapshot_tests {
        use super::*;
        use std::{cell::Cell, io::Write, os::fd::AsRawFd, os::unix::net::UnixStream, rc::Rc};
        use vst3::Steinberg::Linux::{
            IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler,
            ITimerHandlerTrait,
        };

        struct TimerProbe {
            calls: Rc<Cell<usize>>,
            action: Option<Box<dyn Fn()>>,
            on_drop: Option<Box<dyn Fn()>>,
        }

        impl Drop for TimerProbe {
            fn drop(&mut self) {
                if let Some(action) = self.on_drop.take() {
                    action();
                }
            }
        }

        impl Class for TimerProbe {
            type Interfaces = (ITimerHandler,);
        }

        impl ITimerHandlerTrait for TimerProbe {
            unsafe fn onTimer(&self) {
                self.calls.set(self.calls.get() + 1);
                if let Some(action) = &self.action {
                    action();
                }
            }
        }

        fn service_due_timers(fixture: &mut Fixture) {
            // Drive the actual dispatcher without sleeps or a wall-clock race.
            let now = std::time::Instant::now();
            for timer in &mut fixture.run_loop.lock().unwrap().timers {
                timer.due = now;
            }
            crate::plugin::PluginEditorRole::service_run_loop(&mut fixture.fields())
                .expect("service on the initializing thread");
        }

        #[test]
        fn closing_editor_retires_only_its_scope_and_services_factory_without_view() {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let factory = Arc::new(Mutex::new(RunLoopRegistry::new()));
            let calls = Rc::new(Cell::new(0));
            let timer = ComWrapper::new(TimerProbe {
                calls: Rc::clone(&calls),
                action: None,
                on_drop: None,
            })
            .to_com_ptr::<ITimerHandler>()
            .unwrap();
            assert_eq!(
                unsafe { RunLoopRegistry::register_timer(&factory, timer.as_ptr(), 1) },
                kResultOk
            );
            assert_eq!(
                unsafe { RunLoopRegistry::register_timer(&fixture.run_loop, timer.as_ptr(), 1) },
                kResultOk
            );
            {
                let mut fields = fixture.fields();
                fields.factory_run_loop = Some(&factory);
                crate::plugin::PluginEditorRole::close_editor(&mut fields).unwrap();
                assert!(!fields.plugin_view.is_present());
            }
            assert!(fixture.run_loop.lock().unwrap().timers.is_empty());
            assert_eq!(factory.lock().unwrap().timers.len(), 1);
            for timer in &mut factory.lock().unwrap().timers {
                timer.due = std::time::Instant::now();
            }
            let mut fields = fixture.fields();
            fields.factory_run_loop = Some(&factory);
            crate::plugin::PluginEditorRole::service_run_loop(&mut fields).unwrap();
            assert_eq!(calls.get(), 1);
            RunLoopRegistry::shutdown(&factory);
        }

        #[test]
        fn main_role_refuses_factory_callbacks_on_another_control_thread() {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let factory = Arc::new(Mutex::new(RunLoopRegistry::new()));
            let calls = Rc::new(Cell::new(0));
            let timer = ComWrapper::new(TimerProbe {
                calls: Rc::clone(&calls),
                action: None,
                on_drop: None,
            })
            .to_com_ptr::<ITimerHandler>()
            .unwrap();
            assert_eq!(
                unsafe { RunLoopRegistry::register_timer(&factory, timer.as_ptr(), 1) },
                kResultOk
            );
            for timer in &mut factory.lock().unwrap().timers {
                timer.due = std::time::Instant::now();
            }
            let other = std::thread::spawn(|| std::thread::current().id())
                .join()
                .unwrap();
            let mut fields = fixture.fields();
            fields.control_thread = other;
            fields.factory_run_loop = Some(&factory);
            assert!(crate::plugin::PluginEditorRole::service_run_loop(&mut fields).is_err());
            assert_eq!(calls.get(), 0);
            RunLoopRegistry::shutdown(&factory);
            fixture.close().unwrap();
        }

        fn callback_retires_later_timer(re_register: bool) -> (usize, usize) {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let run_loop = Rc::new(fixture.frame.to_com_ptr::<IRunLoop>().expect("run loop"));
            let victim_calls = Rc::new(Cell::new(0));
            let victim = ComWrapper::new(TimerProbe {
                calls: Rc::clone(&victim_calls),
                action: None,
                on_drop: None,
            })
            .to_com_ptr::<ITimerHandler>()
            .expect("victim timer");
            // A weak host reference avoids a registry -> callback -> registry cycle.
            let weak_loop = Rc::downgrade(&run_loop);
            let callback_victim = victim.clone();
            let retired = Cell::new(false);
            let first = ComWrapper::new(TimerProbe {
                calls: Rc::new(Cell::new(0)),
                on_drop: None,
                action: Some(Box::new(move || {
                    if retired.replace(true) {
                        return;
                    }
                    let run_loop = weak_loop.upgrade().expect("live host loop owner");
                    unsafe {
                        assert_eq!(
                            run_loop.unregisterTimer(callback_victim.as_ptr()),
                            kResultOk
                        );
                        if re_register {
                            assert_eq!(
                                run_loop.registerTimer(callback_victim.as_ptr(), 1),
                                kResultOk
                            );
                        }
                    }
                })),
            })
            .to_com_ptr::<ITimerHandler>()
            .expect("first timer");
            unsafe {
                assert_eq!(run_loop.registerTimer(first.as_ptr(), 1), kResultOk);
                assert_eq!(run_loop.registerTimer(victim.as_ptr(), 1), kResultOk);
            }

            service_due_timers(&mut fixture);
            let after_retirement = victim_calls.get();
            service_due_timers(&mut fixture);
            let after_next_turn = victim_calls.get();
            unsafe {
                run_loop.unregisterTimer(first.as_ptr());
                run_loop.unregisterTimer(victim.as_ptr());
            }
            fixture.close().expect("settle the fixture attachment");
            (after_retirement, after_next_turn)
        }

        #[test]
        fn unregistering_a_due_timer_retires_its_captured_callback() {
            assert_eq!(callback_retires_later_timer(false), (0, 0));
        }

        #[test]
        fn registering_the_same_timer_again_does_not_revive_its_old_snapshot() {
            assert_eq!(callback_retires_later_timer(true), (0, 1));
        }

        #[test]
        fn unregistering_the_last_timer_reference_releases_native_code_after_unlock() {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let run_loop = fixture.frame.to_com_ptr::<IRunLoop>().expect("run loop");
            let released = Rc::new(Cell::new(false));
            let unlocked = Rc::new(Cell::new(false));
            let release_observed = Rc::clone(&released);
            let unlock_observed = Rc::clone(&unlocked);
            let weak_registry = Arc::downgrade(&fixture.run_loop);
            let timer = ComWrapper::new(TimerProbe {
                calls: Rc::new(Cell::new(0)),
                action: None,
                on_drop: Some(Box::new(move || {
                    release_observed.set(true);
                    unlock_observed.set(
                        weak_registry
                            .upgrade()
                            .expect("live registry")
                            .try_lock()
                            .is_ok(),
                    );
                })),
            })
            .to_com_ptr::<ITimerHandler>()
            .expect("timer interface");
            let native = timer.as_ptr();
            unsafe {
                assert_eq!(run_loop.registerTimer(native, 1), kResultOk);
            }
            drop(timer);
            unsafe {
                assert_eq!(run_loop.unregisterTimer(native), kResultOk);
            }
            fixture.close().expect("settle the fixture attachment");
            assert!(
                released.get(),
                "unregister releases the last host reference"
            );
            assert!(unlocked.get(), "native Release may reenter the host");
        }

        struct EventProbe {
            calls: Rc<Cell<usize>>,
            fd: i32,
            action: Option<Box<dyn Fn()>>,
        }

        impl Class for EventProbe {
            type Interfaces = (IEventHandler,);
        }

        impl IEventHandlerTrait for EventProbe {
            unsafe fn onFDIsSet(&self, fd: i32) {
                assert_eq!(fd, self.fd, "deliver the registered native descriptor");
                self.calls.set(self.calls.get() + 1);
                if let Some(action) = &self.action {
                    action();
                }
            }
        }

        fn callback_retires_later_fd(re_register: bool) -> (usize, usize) {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let run_loop = Rc::new(fixture.frame.to_com_ptr::<IRunLoop>().expect("run loop"));
            let mut peers = [UnixStream::pair().unwrap(), UnixStream::pair().unwrap()];
            for (_, writer) in &mut peers {
                writer
                    .write_all(b"ready")
                    .expect("make each descriptor readable");
            }
            let victim_fd = peers[1].0.as_raw_fd();
            let victim_calls = Rc::new(Cell::new(0));
            let victim = ComWrapper::new(EventProbe {
                calls: Rc::clone(&victim_calls),
                fd: victim_fd,
                action: None,
            })
            .to_com_ptr::<IEventHandler>()
            .expect("victim event handler");
            let callback_victim = victim.clone();
            let weak_loop = Rc::downgrade(&run_loop);
            let retired = Cell::new(false);
            let first = ComWrapper::new(EventProbe {
                calls: Rc::new(Cell::new(0)),
                fd: peers[0].0.as_raw_fd(),
                action: Some(Box::new(move || {
                    if retired.replace(true) {
                        return;
                    }
                    let run_loop = weak_loop.upgrade().expect("live host loop owner");
                    unsafe {
                        assert_eq!(
                            run_loop.unregisterEventHandler(callback_victim.as_ptr()),
                            kResultOk
                        );
                        if re_register {
                            assert_eq!(
                                run_loop.registerEventHandler(callback_victim.as_ptr(), victim_fd),
                                kResultOk
                            );
                        }
                    }
                })),
            })
            .to_com_ptr::<IEventHandler>()
            .expect("first event handler");
            unsafe {
                assert_eq!(
                    run_loop.registerEventHandler(first.as_ptr(), peers[0].0.as_raw_fd()),
                    kResultOk
                );
                assert_eq!(
                    run_loop.registerEventHandler(victim.as_ptr(), victim_fd),
                    kResultOk
                );
            }
            crate::plugin::PluginEditorRole::service_run_loop(&mut fixture.fields()).unwrap();
            let after_retirement = victim_calls.get();
            crate::plugin::PluginEditorRole::service_run_loop(&mut fixture.fields()).unwrap();
            let after_next_turn = victim_calls.get();
            unsafe {
                run_loop.unregisterEventHandler(first.as_ptr());
                run_loop.unregisterEventHandler(victim.as_ptr());
            }
            fixture.close().expect("settle the fixture attachment");
            (after_retirement, after_next_turn)
        }

        #[test]
        fn unregistering_a_ready_fd_retires_its_captured_callback() {
            assert_eq!(callback_retires_later_fd(false), (0, 0));
        }

        #[test]
        fn registering_the_same_fd_handler_again_does_not_revive_its_old_snapshot() {
            assert_eq!(callback_retires_later_fd(true), (0, 1));
        }

        #[test]
        fn registered_callback_leases_participate_in_the_actual_host_storage_inventory() {
            use crate::host_storage::{
                HostStorageError, HostStorageKind, HostStorageRef, HostStorageVisitor,
            };
            use std::alloc::Layout;

            struct Coverage {
                wanted: [(usize, Layout); 2],
                seen: [bool; 2],
            }
            impl HostStorageVisitor for Coverage {
                fn visit(
                    &mut self,
                    storage: HostStorageRef<'_>,
                ) -> std::result::Result<(), HostStorageError> {
                    for (index, (address, layout)) in self.wanted.iter().enumerate() {
                        if storage.address() == *address {
                            assert_eq!(storage.kind(), HostStorageKind::ArcPayload);
                            assert_eq!(storage.layout(), *layout);
                            self.seen[index] = true;
                        }
                    }
                    Ok(())
                }
            }
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let run_loop = fixture.frame.to_com_ptr::<IRunLoop>().expect("run loop");
            let (read, _write) = UnixStream::pair().unwrap();
            let calls = Rc::new(Cell::new(0));
            let event = ComWrapper::new(EventProbe {
                calls: Rc::clone(&calls),
                fd: read.as_raw_fd(),
                action: None,
            })
            .to_com_ptr::<IEventHandler>()
            .unwrap();
            let timer = ComWrapper::new(TimerProbe {
                calls: Rc::clone(&calls),
                action: None,
                on_drop: None,
            })
            .to_com_ptr::<ITimerHandler>()
            .unwrap();
            unsafe {
                assert_eq!(
                    run_loop.registerEventHandler(event.as_ptr(), read.as_raw_fd()),
                    kResultOk
                );
                assert_eq!(run_loop.registerTimer(timer.as_ptr(), 1), kResultOk);
            }
            let wanted = {
                let registry = fixture.run_loop.lock().unwrap();
                let event = &registry.handlers[0];
                let timer = &registry.timers[0].registration;
                [
                    (
                        Arc::as_ptr(event) as usize,
                        Layout::for_value(event.as_ref()),
                    ),
                    (
                        Arc::as_ptr(timer) as usize,
                        Layout::for_value(timer.as_ref()),
                    ),
                ]
            };
            let mut coverage = Coverage {
                wanted,
                seen: [false; 2],
            };
            fixture.frame.visit_owned_storage(&mut coverage).unwrap();
            assert_eq!(
                coverage.seen, [true; 2],
                "observe both live callback owners"
            );
            unsafe {
                run_loop.unregisterEventHandler(event.as_ptr());
                run_loop.unregisterTimer(timer.as_ptr());
            }
            coverage.seen.fill(false);
            fixture.frame.visit_owned_storage(&mut coverage).unwrap();
            assert_eq!(
                coverage.seen, [false; 2],
                "retired leases leave the registry inventory"
            );
            assert_eq!(calls.get(), 0, "inventory never invokes native callbacks");
            fixture.close().expect("settle the fixture attachment");
        }

        #[test]
        fn failed_registration_does_not_retain_native_callback_ownership() {
            let mut fixture = Fixture::new(kResultOk, kResultOk);
            let run_loop = fixture.frame.to_com_ptr::<IRunLoop>().expect("run loop");
            let poison = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _guard = fixture.run_loop.lock().unwrap();
                panic!("controlled registry poison");
            }));
            assert!(poison.is_err());
            let released = Rc::new(Cell::new(false));
            let observed = Rc::clone(&released);
            let timer = ComWrapper::new(TimerProbe {
                calls: Rc::new(Cell::new(0)),
                action: None,
                on_drop: Some(Box::new(move || observed.set(true))),
            })
            .to_com_ptr::<ITimerHandler>()
            .unwrap();
            unsafe {
                assert_eq!(run_loop.registerTimer(timer.as_ptr(), 1), kInternalError);
            }
            drop(timer);
            assert!(
                released.get(),
                "the failed registration cannot keep a native owner"
            );
            fixture.run_loop.clear_poison();
            assert!(fixture.run_loop.lock().unwrap().timers.is_empty());
            fixture.close().expect("settle the fixture attachment");
        }
    }

    #[test]
    fn failed_editor_removal_cannot_become_a_successful_second_close() {
        let mut fixture = Fixture::new(kResultFalse, kResultOk);
        assert!(
            fixture.close().is_err(),
            "native remove failure must be explicit"
        );
        fixture.removal_result.store(kResultOk, Ordering::SeqCst);
        assert!(
            fixture.close().is_err(),
            "a failed removal cannot lose the live view and pretend a later close succeeded"
        );
        assert_eq!(
            fixture.removals.load(Ordering::SeqCst),
            1,
            "unknown attachment must not be retried as a fresh remove"
        );
        assert_eq!(
            fixture.frame_clears.load(Ordering::SeqCst),
            0,
            "a possibly attached native view must retain its live host frame"
        );
    }

    #[test]
    fn failed_editor_frame_clear_retries_only_frame_clear_not_removed() {
        let mut fixture = Fixture::new(kResultOk, kResultFalse);
        assert!(
            fixture.close().is_err(),
            "native frame clear failure must be explicit"
        );
        fixture.frame_result.store(kResultOk, Ordering::SeqCst);
        fixture
            .close()
            .expect("only a successful frame clear completes closure");
        assert_eq!(
            fixture.removals.load(Ordering::SeqCst),
            1,
            "removed callback is paired once with attached"
        );
        assert_eq!(
            fixture.frame_clears.load(Ordering::SeqCst),
            2,
            "the still-owned view must receive the actual clear retry"
        );
    }

    #[test]
    fn successful_editor_close_is_paired_once_and_repeated_close_is_noop() {
        let mut fixture = Fixture::new(kResultOk, kResultOk);
        fixture.close().expect("removed and cleared");
        fixture.close().expect("already closed");
        assert_eq!(fixture.removals.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 1);
    }
    struct UnusedProcessingRole;
    impl crate::plugin::PluginProcessingRole for UnusedProcessingRole {
        fn set_process_timeline_context(
            &mut self,
            _context: crate::audio::ProcessTimelineContext,
        ) -> Result<()> {
            Ok(())
        }
        fn queue_parameter_at(&mut self, _id: u32, _value: f64, _offset: i32) -> Result<()> {
            Ok(())
        }
        fn queue_unconsumed_editor_values(&mut self) -> Result<bool> {
            Ok(true)
        }
        fn process_bus_audio(&mut self, _buffers: &mut BusAudioBuffers) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn processing_role_without_local_pending_flush_refuses_instead_of_faking_empty() {
        let mut role = UnusedProcessingRole;
        assert_eq!(
            crate::plugin::PluginProcessingRole::flush_pending_parameter_changes(&mut role)
                .unwrap(),
            crate::plugin::PendingParameterFlushOutcome::Refused(
                crate::plugin::PendingParameterFlushRefusal::Unsupported
            )
        );
    }

    #[test]
    fn temporary_editor_role_drop_preserves_owner_view_until_explicit_close() {
        let mut fixture = Fixture::new(kResultOk, kResultOk);
        {
            let roles = crate::plugin::PluginEditorProcessingSplit::from_roles(
                Box::new(fixture.fields()),
                Box::new(UnusedProcessingRole),
            );
            drop(roles);
        }
        assert_eq!(
            fixture.removals.load(Ordering::SeqCst),
            0,
            "a temporary role is not the native view lifetime owner"
        );
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 0);
        fixture
            .close()
            .expect("full native owner explicitly removes its view");
        assert_eq!(fixture.removals.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn temporary_control_only_role_preserves_owner_view_until_explicit_close() {
        let mut fixture = Fixture::new(kResultOk, kResultOk);
        let owner = fixture.native_editor_owner;
        {
            let control = crate::plugin::PluginEditorControl::from_role(Box::new(fixture.fields()));
            assert_eq!(control.attachment_owner().unwrap(), owner);
            drop(control);
        }
        assert_eq!(fixture.removals.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 0);
        fixture
            .close()
            .expect("the original owner explicitly closes the view");
        assert_eq!(fixture.removals.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn failed_remove_reports_exact_native_stage_and_refuses_live_ui() {
        let mut fixture = Fixture::new(kResultFalse, kResultOk);
        assert!(matches!(
            fixture.close(),
            Err(Error::EditorDetachFailed {
                stage: crate::error::EditorDetachStage::Removal,
                result
            }) if result == kResultFalse
        ));
        assert!(
            matches!(
                fixture.fields().resize_editor(800, 600),
                Err(Error::EditorLifecycleBlocked)
            ),
            "unknown attachment cannot perform live UI actions"
        );
        fixture.removal_result.store(kResultOk, Ordering::SeqCst);
        assert!(
            matches!(
                fixture.close(),
                Err(Error::EditorDetachFailed {
                    stage: crate::error::EditorDetachStage::Removal,
                    result
                }) if result == kResultFalse
            ),
            "a later source change does not prove the first failed remove completed"
        );
        assert_eq!(fixture.removals.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn failed_frame_clear_retains_exact_native_step_until_real_cleanup() {
        let mut fixture = Fixture::new(kResultOk, kResultFalse);
        for _ in 0..2 {
            assert!(matches!(
                fixture.close(),
                Err(Error::EditorDetachFailed {
                    stage: crate::error::EditorDetachStage::FrameClear,
                    result
                }) if result == kResultFalse
            ));
        }
        fixture.frame_result.store(kResultOk, Ordering::SeqCst);
        fixture
            .close()
            .expect("actual native frame cleanup accepted");
        assert_eq!(
            fixture.removals.load(Ordering::SeqCst),
            1,
            "successful removed cannot be called twice"
        );
        assert_eq!(fixture.frame_clears.load(Ordering::SeqCst), 3);
    }
}

pub(crate) fn native_editor_processing_layouts() -> [std::alloc::Layout; 2] {
    [
        std::alloc::Layout::new::<PluginEditorFields<'static>>(),
        std::alloc::Layout::new::<PluginProcessFields<'static>>(),
    ]
}

#[test]
#[ignore = "requires the existing owned Note-oracle SDK DLL; no GUI or compatibility claim"]
fn native_stop_deactivates_loaded_and_retained_active_but_stopped_owners() {
    let path = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN").expect("existing owned SDK DLL"),
    );
    assert!(path.is_absolute() && path.is_file());
    let mut native = PluginImpl::load_class(
        &path,
        "6E4F05A12D8B4C639F017B42A4C2E611",
        crate::PluginInterfaceSupport::default(),
    )
    .unwrap();
    assert!(native.is_active && !native.processing_state());
    native.stop_processing().unwrap();
    assert!(!native.is_active && !native.processing_state());
    native.stop_processing().unwrap();
    assert!(!native.is_active && !native.processing_state());
    native.start_processing().unwrap();
    assert!(native.is_active && native.processing_state());
    native.reactivate_configuration_stopped().unwrap();
    assert!(native.is_active && !native.processing_state());
    native.stop_processing().unwrap();
    assert!(!native.is_active && !native.processing_state());
}

#[test]
#[ignore = "requires the existing owned Note-oracle DLL; SDK anchored/legacy mutator ownership only"]
fn native_anchored_musical_context_rejects_independent_tempo_and_keeps_explicit_meter_playing() {
    use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
    use IProcessContextRequirements_::Flags_ as R;
    use ProcessContext_::StatesAndFlags_ as S;
    let flag =
        |value| super::utils::checked_sdk_enum_u32(value).expect("SDK context flag fits u32");
    let path = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN").expect("existing owned SDK DLL"),
    );
    assert!(path.is_absolute() && path.is_file());
    let mut native = PluginImpl::load_class(
        &path,
        "6E4F05A12D8B4C639F017B42A4C2E611",
        crate::PluginInterfaceSupport::default(),
    )
    .unwrap();
    native.set_audio_config(48_000.0, 4);
    native.start_processing().unwrap();
    assert_eq!(
        native.process_data.as_ref().unwrap().musical_reference,
        None
    );
    let reference = ProcessMusicalReference::new(-1, 7, 3, 4).unwrap();
    native
        .set_process_musical_timeline_context(
            ProcessTimelineContext {
                sample_position: -17,
                sample_rate: 48_000,
            },
            reference,
        )
        .unwrap();
    let before = {
        let data = native.process_data.as_ref().unwrap();
        (
            native.tempo,
            data.transport_tempo,
            data.process_context.tempo,
            data.process_context.projectTimeMusic,
            data.process_context.state,
        )
    };
    assert!(matches!(
        native.set_tempo(140.0),
        Err(Error::MusicalTime(MusicalTimeError::AnchoredTempo))
    ));
    let data = native.process_data.as_ref().unwrap();
    assert_eq!(
        (
            native.tempo,
            data.transport_tempo,
            data.process_context.tempo,
            data.process_context.projectTimeMusic,
            data.process_context.state
        ),
        before
    );
    // These independent explicit SDK caller facts remain legal. They are not
    // inferred from the reference and do not establish product meter/transport.
    native.set_time_signature(7, 8).unwrap();
    native.set_playing(true).unwrap();
    let data = native.process_data.as_ref().unwrap();
    assert_eq!(data.musical_reference, Some(reference));
    assert_eq!(data.process_context.tempo, before.2);
    assert_eq!(data.process_context.projectTimeMusic, before.3);
    assert_eq!(
        (
            native.time_sig_numerator,
            native.time_sig_denominator,
            native.playing
        ),
        (7, 8, true)
    );
    if process_context_needs(
        data.process_context_requirements,
        flag(R::kNeedTimeSignature),
    ) {
        assert_eq!(
            (
                data.process_context.timeSigNumerator,
                data.process_context.timeSigDenominator
            ),
            (7, 8)
        );
        assert_ne!(data.process_context.state & flag(S::kTimeSigValid), 0);
    }
    assert_eq!(
        data.process_context.state & flag(S::kPlaying) != 0,
        process_context_needs(
            data.process_context_requirements,
            flag(R::kNeedTransportState)
        )
    );
    assert_eq!(data.process_context.barPositionMusic, 0.0);
    assert_eq!(data.process_context.state & flag(S::kBarPositionValid), 0);
    let metered = ProcessMusicalReference::new(0, 1, 1, 2)
        .unwrap()
        .with_time_signature(7, 8)
        .unwrap();
    native
        .set_process_musical_timeline_context(
            ProcessTimelineContext {
                sample_position: -48_000,
                sample_rate: 48_000,
            },
            metered,
        )
        .unwrap();
    let snapshot = |native: &PluginImpl| {
        let data = native.process_data.as_ref().unwrap();
        (
            native.time_sig_numerator,
            native.time_sig_denominator,
            data.musical_reference,
            data.process_context.projectTimeSamples,
            data.process_context.projectTimeMusic.to_bits(),
            data.process_context.barPositionMusic.to_bits(),
            data.process_context.timeSigNumerator,
            data.process_context.timeSigDenominator,
            data.process_context.state,
        )
    };
    let before_meter = snapshot(&native);
    assert_eq!(before_meter.5, (-3.5_f64).to_bits());
    assert!(matches!(
        native.set_time_signature(3, 4),
        Err(Error::MusicalTime(MusicalTimeError::AnchoredTimeSignature))
    ));
    assert_eq!(snapshot(&native), before_meter);
    native
        .set_process_timeline_context(ProcessTimelineContext {
            sample_position: -5,
            sample_rate: 48_000,
        })
        .unwrap();
    assert_eq!(
        native.process_data.as_ref().unwrap().musical_reference,
        None
    );
    native.set_tempo(140.0).unwrap();
    assert_eq!(native.tempo, 140.0);
    native.stop_processing().unwrap();
    native.start_processing().unwrap();
    assert_eq!(
        native.process_data.as_ref().unwrap().musical_reference,
        None
    );
}

#[test]
#[ignore = "requires rebuilt MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN mode7; actual DLL DSP literal music/PCM, not Audio VST transport admission"]
fn native_anchored_musical_context_reaches_sidechain_dsp_with_literal_bits() {
    use crate::audio::{BusDirection, MediaType, ProcessMusicalReference, ProcessTimelineContext};
    use crate::{Plugin, Vst3Host};

    // Only the existing state envelope is decoded here. Q/tempo expectations
    // live as independent literal bits inside the actual DLL's process callback.
    fn observe(plugin: &Plugin) -> (Vec<u8>, f64, u64) {
        let bytes = plugin
            .save_state()
            .expect("same component after scoped DSP join");
        let state = decode_state_snapshot(&bytes).unwrap();
        assert_eq!(state.component.len(), 32);
        assert_eq!(&state.component[..4], b"MSS1");
        assert_eq!(&state.component[4..8], &1_u32.to_le_bytes());
        assert_eq!(&state.component[16..20], &7_u32.to_le_bytes());
        assert_eq!(&state.component[20..24], b"MSA7");
        let controller = state.controller.as_ref().expect("separate controller");
        assert_eq!(controller.len(), 20);
        assert_eq!(&controller[..8], &state.component[..8]);
        assert_eq!(&controller[16..20], &state.component[16..20]);
        let gain = f64::from_le_bytes(state.component[8..16].try_into().unwrap());
        let attempts = u64::from_le_bytes(state.component[24..32].try_into().unwrap());
        (bytes, gain, attempts)
    }
    fn invalid_rate(result: Result<()>, anchored: bool) {
        if anchored {
            assert!(matches!(
                result,
                Err(Error::MusicalTime(MusicalTimeError::SampleRate))
            ));
        } else {
            assert!(matches!(result, Err(Error::InvalidParameter(_))));
        }
    }

    let path = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")
            .expect("rebuilt existing sidechain DLL with independent mode7"),
    );
    assert!(path.is_absolute() && path.is_file());
    for rate in [44_100_u32, 48_000] {
        let mut host = Vst3Host::builder()
            .sample_rate(f64::from(rate))
            .block_size(4)
            .input_channels(2)
            .output_channels(2)
            .build()
            .unwrap();
        for scoped in [false, true] {
            for anchored in [false, true] {
                for start in [-17, i64::MAX - 32] {
                    let mut plugin = host
                        .load_plugin_class(&path, "7486AF22234A480B9DF13173F12EB620")
                        .expect("actual existing sidechain class");
                    let mut configuration = b"MSS1".to_vec();
                    configuration.extend_from_slice(&1_u32.to_le_bytes());
                    configuration.extend_from_slice(&0.5_f64.to_le_bytes());
                    configuration.extend_from_slice(&7_u32.to_le_bytes());
                    let state = encode_state_snapshot(&StateSnapshot {
                        component: configuration.clone(),
                        controller: Some(configuration),
                    })
                    .unwrap();
                    plugin.load_state(&state).unwrap();
                    for index in 0..3 {
                        plugin
                            .set_bus_active(MediaType::Audio, BusDirection::Input, index, true)
                            .unwrap();
                    }
                    plugin
                        .set_bus_active(MediaType::Audio, BusDirection::Output, 0, true)
                        .unwrap();
                    assert_eq!(plugin.latency_samples(), 3);
                    plugin.start_processing().unwrap();
                    let (initial_state, initial_gain, initial_attempts) = observe(&plugin);
                    assert_eq!((initial_gain, initial_attempts), (0.5, 0));
                    let context = ProcessTimelineContext {
                        sample_position: start,
                        sample_rate: rate,
                    };
                    let reference =
                        ProcessMusicalReference::new(start - 1, i64::from(rate), 3, 4).unwrap();
                    let overflow_context = ProcessTimelineContext {
                        sample_position: i64::MAX - 6,
                        sample_rate: rate,
                    };
                    let overflow_reference =
                        ProcessMusicalReference::new(i64::MAX - 7, i64::from(rate), 3, 4).unwrap();
                    let bad_context = ProcessTimelineContext {
                        sample_position: start,
                        sample_rate: if rate == 44_100 { 48_000 } else { 44_100 },
                    };
                    // Two complete native windows use the same object. Window0
                    // observes the retained context after a refused setter;
                    // window1 proves a refused overflow consumed no queued point
                    // or DSP call. A successful position-only setter then clears
                    // the same object's prior anchor before actual None DSP.
                    for pass in 0..2 {
                        let mut buffers = plugin.create_bus_audio_buffers(9).unwrap();
                        assert_eq!((buffers.inputs.len(), buffers.outputs.len()), (3, 1));
                        for (channel, samples) in buffers.inputs[0].channels.iter_mut().enumerate()
                        {
                            samples.fill(if channel == 0 { 1.0 } else { -1.0 });
                        }
                        for samples in &mut buffers.outputs[0].channels {
                            samples.fill(-99.0);
                        }
                        let unmodified = buffers.clone();
                        plugin
                            .set_parameter_at(0, if pass == 0 { 0.75 } else { 0.25 }, 0)
                            .unwrap();
                        if scoped {
                            let split = plugin.split_editor_processing().unwrap();
                            let mut processor = split.processor;
                            std::thread::scope(|scope| {
                                scope
                                    .spawn(|| {
                                        if anchored && pass == 0 {
                                            processor
                                                .set_process_musical_timeline_context(
                                                    context, reference,
                                                )
                                                .unwrap();
                                        } else {
                                            processor
                                                .set_process_timeline_context(context)
                                                .unwrap();
                                        }
                                        if pass == 0 {
                                            invalid_rate(
                                                if anchored {
                                                    processor.set_process_musical_timeline_context(
                                                        bad_context,
                                                        reference,
                                                    )
                                                } else {
                                                    processor
                                                        .set_process_timeline_context(bad_context)
                                                },
                                                anchored,
                                            );
                                            assert_eq!(buffers, unmodified);
                                        } else {
                                            if anchored {
                                                processor
                                                    .set_process_musical_timeline_context(
                                                        overflow_context,
                                                        overflow_reference,
                                                    )
                                                    .unwrap();
                                            } else {
                                                processor
                                                    .set_process_timeline_context(overflow_context)
                                                    .unwrap();
                                            }
                                            assert!(matches!(
                                                processor.process_bus_audio(&mut buffers),
                                                Err(Error::NativeEvent(
                                                    NativeEventError::InvalidFrames
                                                ))
                                            ));
                                            assert_eq!(buffers, unmodified);
                                            processor
                                                .set_process_timeline_context(context)
                                                .unwrap();
                                        }
                                        processor.process_bus_audio(&mut buffers).unwrap();
                                    })
                                    .join()
                                    .expect("joined real scoped DSP thread");
                            });
                            drop(processor);
                            drop(split.editor);
                        } else {
                            if anchored && pass == 0 {
                                plugin
                                    .set_process_musical_timeline_context(context, reference)
                                    .unwrap();
                            } else {
                                plugin.set_process_timeline_context(context).unwrap();
                            }
                            if pass == 0 {
                                invalid_rate(
                                    if anchored {
                                        plugin.set_process_musical_timeline_context(
                                            bad_context,
                                            reference,
                                        )
                                    } else {
                                        plugin.set_process_timeline_context(bad_context)
                                    },
                                    anchored,
                                );
                                assert_eq!(buffers, unmodified);
                            } else {
                                if anchored {
                                    plugin
                                        .set_process_musical_timeline_context(
                                            overflow_context,
                                            overflow_reference,
                                        )
                                        .unwrap();
                                } else {
                                    plugin
                                        .set_process_timeline_context(overflow_context)
                                        .unwrap();
                                }
                                assert!(matches!(
                                    plugin.process_bus_audio(&mut buffers),
                                    Err(Error::NativeEvent(NativeEventError::InvalidFrames))
                                ));
                                assert_eq!(buffers, unmodified);
                                plugin.set_process_timeline_context(context).unwrap();
                            }
                            plugin.process_bus_audio(&mut buffers).unwrap();
                        }
                        let (_, gain, attempts) = observe(&plugin);
                        assert_eq!(
                            attempts,
                            if pass == 0 { 3 } else { 6 },
                            "refused call cannot reach DLL process"
                        );
                        assert_eq!(
                            gain.to_bits(),
                            if pass == 0 { 0.75_f64 } else { 0.25_f64 }.to_bits()
                        );
                        for (channel, samples) in buffers.outputs[0].channels.iter().enumerate() {
                            for (frame, actual) in samples.iter().enumerate() {
                                // Independent literal PCM: three-frame delay of
                                // main-input * 2 * the retained parameter gain,
                                // plus a per-native-chunk mode/rate tag.
                                let row = frame / 4;
                                let tag =
                                    (1 + row + if rate == 44_100 { 0 } else { 4 }) as f32 / 16.0;
                                let tag = if anchored && pass == 0 { tag } else { -tag };
                                let delayed = match (pass, frame < 3) {
                                    (0, true) => 0.0,
                                    (0, false) | (1, true) => 1.5,
                                    (1, false) => 0.5,
                                    _ => unreachable!(),
                                };
                                let expected = delayed + tag;
                                let expected = if channel == 0 { expected } else { -expected };
                                assert_eq!(actual.to_bits(), expected.to_bits(), "rate={rate} start={start} scoped={scoped} anchored={anchored} pass={pass} channel={channel} frame={frame}");
                            }
                        }
                    }
                    if anchored {
                        let mut guarded = plugin.create_bus_audio_buffers(9).unwrap();
                        for (channel, samples) in guarded.inputs[0].channels.iter_mut().enumerate()
                        {
                            samples.fill(if channel == 0 { 1.0 } else { -1.0 });
                        }
                        for samples in &mut guarded.outputs[0].channels {
                            samples.fill(-99.0);
                        }
                        let unmodified = guarded.clone();
                        plugin
                            .set_process_musical_timeline_context(context, reference)
                            .unwrap();
                        plugin
                            .send_plugin_event(PluginEvent {
                                bus_index: 0,
                                sample_offset: 0,
                                ppq_position: 0.0,
                                flags: 0,
                                data: crate::midi::PluginEventData::NoteOn {
                                    channel: 0,
                                    pitch: 60,
                                    tuning: 0.0,
                                    velocity: 0.5,
                                    length: 0,
                                    note_id: 777,
                                },
                            })
                            .unwrap();
                        plugin.set_parameter_at(0, 0.75, 0).unwrap();
                        let result = if scoped {
                            let split = plugin.split_editor_processing().unwrap();
                            let mut processor = split.processor;
                            let result = std::thread::scope(|scope| {
                                scope
                                    .spawn(|| processor.process_bus_audio(&mut guarded))
                                    .join()
                                    .unwrap()
                            });
                            drop(processor);
                            drop(split.editor);
                            result
                        } else {
                            plugin.process_bus_audio(&mut guarded)
                        };
                        assert!(matches!(
                            result,
                            Err(Error::NativeEvent(NativeEventError::PendingEvents))
                        ));
                        assert_eq!(guarded, unmodified);
                        assert!(
                            matches!(plugin.save_state(), Err(Error::PendingParameterDelivery)),
                            "refusal must retain the original queued parameter"
                        );
                        // Explicit SDK caller recovery preserves the original None
                        // event route. This fixture does not implement Note DSP:
                        // only the Some rejection, PCM and actual call count qualify.
                        plugin.set_process_timeline_context(context).unwrap();
                        if scoped {
                            let split = plugin.split_editor_processing().unwrap();
                            let mut processor = split.processor;
                            std::thread::scope(|scope| {
                                scope
                                    .spawn(|| processor.process_bus_audio(&mut guarded))
                                    .join()
                                    .unwrap()
                            })
                            .unwrap();
                            drop(processor);
                            drop(split.editor);
                        } else {
                            plugin.process_bus_audio(&mut guarded).unwrap();
                        }
                        let (_, gain, attempts) = observe(&plugin);
                        assert_eq!(
                            (gain, attempts),
                            (0.75, 9),
                            "only the explicit valid recovery's three calls reached the same DLL"
                        );
                        for (channel, samples) in guarded.outputs[0].channels.iter().enumerate() {
                            for (frame, actual) in samples.iter().enumerate() {
                                let tag = (1 + frame / 4 + if rate == 44_100 { 0 } else { 4 })
                                    as f32
                                    / 16.0;
                                let expected = if frame < 3 { 0.5 } else { 1.5 } - tag;
                                let expected = if channel == 0 { expected } else { -expected };
                                assert_eq!(actual.to_bits(), expected.to_bits());
                            }
                        }
                    }
                    plugin.stop_processing().unwrap();
                    // Restore the earlier real same-object configuration with a
                    // recorded count0. Audit is intentionally not DSP state:
                    // original gain restores; actual attempt history remains.
                    plugin.load_state(&initial_state).unwrap();
                    let (_, gain, attempts) = observe(&plugin);
                    assert_eq!((gain, attempts), (0.5, if anchored { 9 } else { 6 }));
                    plugin.stop_processing().unwrap();
                }
            }
        }
    }
}

#[cfg(test)]
mod cache_policy_tests;

#[test]
#[ignore = "requires the owned VST3 sidechain binary with step tempo mode 12"]
fn native_tempo_changes_reach_sidechain_dsp_and_automation() {
    use crate::audio::{BusDirection, MediaType, ProcessTimelineContext};
    use crate::Vst3Host;

    let path = std::path::PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")
            .expect("rebuilt step tempo fixture"),
    );
    assert!(path.is_absolute() && path.is_file());
    let rate = 48_000;
    let initial = ProcessMusicalReference::new(67, 288_000, 1, 2).unwrap();
    let changes = [
        ProcessTempoChange {
            sample_offset: 2,
            reference: ProcessMusicalReference::new(9, i64::from(rate), 1, 4).unwrap(),
        },
        ProcessTempoChange {
            sample_offset: 7,
            reference: ProcessMusicalReference::new(3, i64::from(rate), 3, 4).unwrap(),
        },
    ];
    let mut host = Vst3Host::builder()
        .sample_rate(f64::from(rate))
        .block_size(4)
        .input_channels(2)
        .output_channels(2)
        .build()
        .unwrap();
    for scoped in [false, true] {
        let mut plugin = host
            .load_plugin_class(&path, "7486AF22234A480B9DF13173F12EB620")
            .unwrap();
        let mut configuration = b"MSS1".to_vec();
        configuration.extend_from_slice(&1_u32.to_le_bytes());
        configuration.extend_from_slice(&0.5_f64.to_le_bytes());
        configuration.extend_from_slice(&12_u32.to_le_bytes());
        plugin
            .load_state(
                &encode_state_snapshot(&StateSnapshot {
                    component: configuration.clone(),
                    controller: Some(configuration),
                })
                .unwrap(),
            )
            .unwrap();
        for index in 0..3 {
            plugin
                .set_bus_active(MediaType::Audio, BusDirection::Input, index, true)
                .unwrap();
        }
        plugin
            .set_bus_active(MediaType::Audio, BusDirection::Output, 0, true)
            .unwrap();
        let latency = plugin.latency_samples() as usize;
        assert_eq!(latency, 3);
        plugin.start_processing().unwrap();
        plugin
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: 5,
                    sample_rate: rate,
                },
                initial,
            )
            .unwrap();
        plugin.set_playing(true).unwrap();
        for (offset, value) in [(1, 0.25), (2, 0.75), (7, 0.125)] {
            plugin.set_parameter_at(0, value, offset).unwrap();
        }
        let mut buffers = plugin.create_bus_audio_buffers(12).unwrap();
        buffers.inputs[0].channels[0].fill(1.0);
        buffers.inputs[0].channels[1].fill(-0.5);
        if scoped {
            let mut processor = plugin.split_editor_processing().unwrap().processor;
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        processor.process_bus_audio_with_tempo_changes(&mut buffers, None, &changes)
                    })
                    .join()
                    .unwrap()
                    .unwrap();
            });
        } else {
            plugin
                .process_bus_audio_with_tempo_changes(&mut buffers, None, &changes)
                .unwrap();
        }
        for (frame, actual) in buffers.outputs[0].channels[0].iter().copied().enumerate() {
            let expected = frame.checked_sub(latency).map_or(0.0, |signal| {
                let gain = match signal {
                    // The first point is at sample 1. The fixture interpolates
                    // from the restored value at the preceding sample.
                    0 => 0.375,
                    1 => 0.25,
                    2..=6 => 0.75,
                    _ => 0.125,
                };
                let tempo = match signal {
                    0..=1 => 120.0,
                    2..=6 => 240.0,
                    _ => 80.0,
                };
                2.0 * (gain + (5 + signal) as f32 / 1024.0 + tempo / 1024.0 + 0.125)
            });
            assert_eq!(actual, expected, "scoped={scoped} frame={frame}");
            assert_eq!(buffers.outputs[0].channels[1][frame], -0.5 * expected);
        }
        plugin.stop_processing().unwrap();
    }
}

#[cfg(test)]
mod initial_parameter_input_tests;

#[cfg(test)]
mod controller_presentation_tests;

#[cfg(test)]
mod parameter_metadata_tests;

#[cfg(test)]
mod audio_bus_observation_tests;

#[cfg(test)]
mod processing_resource_tests;

#[cfg(test)]
#[allow(clippy::unnecessary_cast)]
mod checked_native_note_tests {
    use super::*;
    use crate::audio::{AudioBusConfig, NativeEventBusRole};
    use crate::midi::PluginEventData;
    use crate::plugin::PluginProcessingRole;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use vst3::{Class, ComRef};

    type Received = (i32, i32, i32, i16, i16, u32);
    type ReceivedExpression = (i32, i32, u32, i32, u64);
    #[derive(Default)]
    struct Observations {
        calls: usize,
        received: Vec<Vec<Received>>,
        received_expressions: Vec<Vec<ReceivedExpression>>,
        frames: Vec<i32>,
        positions: Vec<(i64, i64, u32)>,
        musical: Vec<[u64; 5]>,
        event_ppq: Vec<Vec<u64>>,
        parameters: Vec<Vec<(u32, i32, u64)>>,
        native_io: Vec<(i32, i32, bool, bool, bool)>,
    }
    struct Processor {
        observed: Arc<Mutex<Observations>>,
        fail_call: Arc<AtomicUsize>,
        context_fault: Arc<AtomicUsize>,
        inject_legacy: Arc<AtomicBool>,
        original_ingress: ComPtr<IEventList>,
        active_notes: ComWrapper<ActiveNoteEventList>,
        active_busy: Arc<AtomicBool>,
        flush_fault: Arc<AtomicUsize>,
        output_owner: ComWrapper<ParameterChanges>,
        output_event_owner: ComWrapper<HostEventList>,
    }
    impl Class for Processor {
        type Interfaces = (IAudioProcessor,);
    }
    impl IAudioProcessorTrait for Processor {
        unsafe fn setBusArrangements(&self, _: *mut u64, _: i32, _: *mut u64, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getBusArrangement(&self, _: i32, _: i32, arr: *mut u64) -> tresult {
            unsafe {
                *arr = 1;
            }
            kResultOk
        }
        unsafe fn canProcessSampleSize(&self, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getLatencySamples(&self) -> u32 {
            0
        }
        unsafe fn setupProcessing(&self, _: *mut ProcessSetup) -> tresult {
            kResultOk
        }
        unsafe fn setProcessing(&self, _: u8) -> tresult {
            kResultOk
        }
        unsafe fn getTailSamples(&self) -> u32 {
            0
        }
        unsafe fn process(&self, data: *mut ProcessData) -> tresult {
            // SAFETY: the actual SDK entry receives the fixture's wired stable
            // ProcessData, event COM owner and mono output storage.
            let data = unsafe { &mut *data };
            if self.inject_legacy.swap(false, Ordering::Relaxed) {
                let mut late: Event = unsafe { std::mem::zeroed() };
                late.r#type = kNoteOnEvent as u16;
                late.ppqPosition = 0.0;
                late.__field0.noteOn = NoteOnEvent {
                    channel: 2,
                    pitch: 60,
                    tuning: 0.0,
                    velocity: 0.5,
                    length: 0,
                    noteId: 999,
                };
                assert_eq!(
                    unsafe { self.original_ingress.addEvent(&mut late) },
                    kResultOk
                );
            }
            let mut received = Vec::new();
            let mut event_ppq = Vec::new();
            let mut expressions = Vec::new();
            if self.active_busy.swap(false, Ordering::Relaxed) {
                self.active_notes.test_busy_query();
            }
            let events = unsafe { ComRef::from_raw(data.inputEvents) };
            for index in 0..events
                .as_ref()
                .map_or(0, |events| unsafe { events.getEventCount() })
            {
                let events = events.as_ref().unwrap();
                let mut event: Event = unsafe { std::mem::zeroed() };
                assert_eq!(unsafe { events.getEvent(index, &mut event) }, kResultOk);
                event_ppq.push(event.ppqPosition.to_bits());
                let (id, channel, pitch, velocity) = match event.r#type as u32 {
                    value if value == kNoteOnEvent as u32 => {
                        let note = unsafe { event.__field0.noteOn };
                        (note.noteId, note.channel, note.pitch, note.velocity)
                    }
                    value if value == kNoteOffEvent as u32 => {
                        let note = unsafe { event.__field0.noteOff };
                        (note.noteId, note.channel, note.pitch, note.velocity)
                    }
                    value if value == kNoteExpressionValueEvent as u32 => {
                        let expression = unsafe { event.__field0.noteExpressionValue };
                        expressions.push((
                            event.sampleOffset,
                            event.busIndex,
                            expression.typeId,
                            expression.noteId,
                            expression.value.to_bits(),
                        ));
                        continue;
                    }
                    _ => panic!("only the admitted scalar Note subset"),
                };
                received.push((
                    event.sampleOffset,
                    event.busIndex,
                    id,
                    channel,
                    pitch,
                    velocity.to_bits(),
                ));
            }
            let mut parameters = Vec::new();
            if let Some(changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
                for index in 0..unsafe { changes.getParameterCount() } {
                    let queue =
                        unsafe { ComRef::from_raw(changes.getParameterData(index)) }.unwrap();
                    for point in 0..unsafe { queue.getPointCount() } {
                        let mut offset = -1;
                        let mut value = f64::NAN;
                        assert_eq!(
                            unsafe { queue.getPoint(point, &mut offset, &mut value) },
                            kResultOk
                        );
                        parameters.push((
                            unsafe { queue.getParameterId() },
                            offset,
                            value.to_bits(),
                        ));
                    }
                }
            }
            let mut observed = self.observed.lock().unwrap();
            observed.calls += 1;
            let call = observed.calls;
            observed.received.push(received);
            observed.received_expressions.push(expressions);
            observed.event_ppq.push(event_ppq);
            observed.frames.push(data.numSamples);
            observed.parameters.push(parameters);
            observed.native_io.push((
                data.numInputs,
                data.numOutputs,
                data.inputs.is_null(),
                data.outputs.is_null(),
                data.inputEvents.is_null(),
            ));
            let context = unsafe { &*data.processContext };
            observed.positions.push((
                context.projectTimeSamples,
                context.continousTimeSamples,
                context.state,
            ));
            observed.musical.push([
                context.projectTimeMusic.to_bits(),
                context.tempo.to_bits(),
                context.barPositionMusic.to_bits(),
                context.timeSigNumerator as u64,
                context.timeSigDenominator as u64,
            ]);
            // Adversarial native mutation: the host must reject an unrepresentable
            // next sample position without skipping per-call cleanup.
            match self.context_fault.load(Ordering::Relaxed) {
                1 => unsafe { (*data.processContext).projectTimeSamples = i64::MAX },
                2 => unsafe { (*data.processContext).continousTimeSamples = i64::MAX },
                3 => unsafe { (*data.processContext).sampleRate = 44_100.0 },
                _ => {}
            }
            // A failed native block deliberately writes native output too. It
            // must not become caller PCM, unlike the preceding successful chunk.
            if data.numSamples != 0 {
                let output = unsafe { &mut *data.outputs };
                output.silenceFlags = 0;
                let samples = unsafe {
                    std::slice::from_raw_parts_mut(
                        *output.__field0.channelBuffers32,
                        data.numSamples as usize,
                    )
                };
                samples.fill(call as f32 * 0.25);
            }
            let fault = self.flush_fault.load(Ordering::Relaxed);
            if matches!(fault, 1..=3 | 5..=12) {
                let changes = unsafe { ComRef::from_raw(data.outputParameterChanges) }.unwrap();
                let id = 77;
                let mut index = -1;
                let queue =
                    unsafe { ComRef::from_raw(changes.addParameterData(&id, &mut index)) }.unwrap();
                assert_eq!(
                    unsafe { queue.addPoint(0, call as f64 / 4.0, &mut index) },
                    kResultOk
                );
                let mut event: Event = unsafe { std::mem::zeroed() };
                event.r#type = kNoteOnEvent as u16;
                event.__field0.noteOn = NoteOnEvent {
                    channel: 0,
                    pitch: 60,
                    tuning: 0.0,
                    velocity: 0.5,
                    length: 0,
                    noteId: 500 + call as i32,
                };
                let events = unsafe { ComRef::from_raw(data.outputEvents) }.unwrap();
                assert_eq!(unsafe { events.addEvent(&mut event) }, kResultOk);
                if fault == 12 {
                    assert_eq!(unsafe { events.addEvent(ptr::null_mut()) }, kResultFalse);
                }
                if let Some((offset, bus)) = match fault {
                    5 => Some((-1, 0)),
                    6 => Some((data.numSamples, 0)),
                    7 => Some((data.numSamples - 1, 0)),
                    8 => Some((0, -1)),
                    9 => Some((0, 1)),
                    10 => Some((0, 3)),
                    11 => Some((0, 2)),
                    _ => None,
                } {
                    event.sampleOffset = offset;
                    event.busIndex = bus;
                    assert_eq!(unsafe { events.addEvent(&mut event) }, kResultOk);
                }
            }
            if fault == 2 {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _guard = self.output_owner.queues.lock().unwrap();
                    panic!("controlled output COM owner poison after native input");
                }))
                .is_err());
            } else if fault == 3 {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _guard = self.output_event_owner.events.lock().unwrap();
                    panic!("controlled output event owner poison after native input");
                }))
                .is_err());
            } else if fault == 4 {
                data.numSamples = 123;
                data.numInputs = 55;
                data.numOutputs = 56;
                data.inputs = ptr::null_mut();
                data.outputs = ptr::null_mut();
                data.inputEvents = ptr::null_mut();
                data.outputEvents = ptr::null_mut();
                data.inputParameterChanges = ptr::null_mut();
                data.outputParameterChanges = ptr::null_mut();
                data.processContext = ptr::null_mut();
            }
            if self.fail_call.load(Ordering::Relaxed) == call {
                kResultFalse
            } else {
                kResultOk
            }
        }
    }

    struct Fixture {
        processor: ComPtr<IAudioProcessor>,
        observed: Arc<Mutex<Observations>>,
        fail_call: Arc<AtomicUsize>,
        context_fault: Arc<AtomicUsize>,
        inject_legacy: Arc<AtomicBool>,
        active_busy: Arc<AtomicBool>,
        flush_fault: Arc<AtomicUsize>,
        data: Option<Box<HostProcessData>>,
        activation: BusActivationState,
        handler: Option<ComWrapper<ComponentHandler>>,
        parameters: Vec<ParameterChange>,
        input: ComWrapper<HostEventList>,
        output: ComWrapper<HostEventList>,
        chunks: Vec<Option<PluginEvent>>,
        gui: Arc<Mutex<Vec<(u32, f64)>>>,
        feedback: Arc<ArrayQueue<(u32, f64)>>,
        emitted: Arc<ArrayQueue<PluginEvent>>,
        deferred: ArrayQueue<(u32, f64)>,
        host: ComWrapper<HostApplication>,
        midi_mapping: MidiMappingCache,
    }
    impl Fixture {
        fn new() -> Self {
            let observed = Arc::new(Mutex::new(Observations::default()));
            let fail_call = Arc::new(AtomicUsize::new(0));
            let context_fault = Arc::new(AtomicUsize::new(0));
            let inject_legacy = Arc::new(AtomicBool::new(false));
            let input = create_event_list();
            let active_notes = ComWrapper::new(ActiveNoteEventList::new());
            let active_busy = Arc::new(AtomicBool::new(false));
            let flush_fault = Arc::new(AtomicUsize::new(0));
            let output_parameters = ComWrapper::new(ParameterChanges::default());
            let output = create_event_list();
            let processor = ComWrapper::new(Processor {
                observed: Arc::clone(&observed),
                fail_call: Arc::clone(&fail_call),
                context_fault: Arc::clone(&context_fault),
                inject_legacy: Arc::clone(&inject_legacy),
                original_ingress: input.to_com_ptr::<IEventList>().unwrap(),
                active_notes: active_notes.clone(),
                active_busy: Arc::clone(&active_busy),
                flush_fault: Arc::clone(&flush_fault),
                output_owner: output_parameters.clone(),
                output_event_owner: output.clone(),
            })
            .to_com_ptr::<IAudioProcessor>()
            .unwrap();
            let mut native_output: AudioBusBuffers = unsafe { std::mem::zeroed() };
            native_output.numChannels = 1;
            let mut native_outputs = vec![native_output];
            let mut samples =
                build_typed_sample_buffers::<f32>(4, &[], &[], &native_outputs, &[true]);
            native_outputs[0].__field0.channelBuffers32 =
                samples.output_channel_ptrs.0[0].as_mut_ptr();
            let mut data = Box::new(HostProcessData {
                process_data: unsafe { std::mem::zeroed() },
                sample_buffers: HostSampleBuffers::F32(samples),
                input_bus_buffers: vec![],
                output_bus_buffers: native_outputs,
                process_context: unsafe { std::mem::zeroed() },
                process_context_requirements: None,
                transport_tempo: 120.0,
                musical_reference: None,
                active_note_events: active_notes,
                input_param_changes: ComWrapper::new(ParameterChanges::default()),
                automation_input: None,
                output_param_changes:
                    crate::internal::automation_output::NativeParameterOutput::Legacy(
                        output_parameters,
                    ),
            });
            data.process_context.sampleRate = 48_000.0;
            data.process_data.numOutputs = 1;
            data.process_data.outputs = data.output_bus_buffers.as_mut_ptr();
            data.process_data.symbolicSampleSize = SymbolicSampleSizes_::kSample32 as i32;
            data.process_data.inputEvents = input.as_com_ref::<IEventList>().unwrap().as_ptr();
            data.process_data.outputEvents = output.as_com_ref::<IEventList>().unwrap().as_ptr();
            data.process_data.inputParameterChanges = data
                .input_param_changes
                .as_com_ref::<IParameterChanges>()
                .unwrap()
                .as_ptr();
            data.process_data.outputParameterChanges = data.output_param_changes.as_ptr();
            data.process_data.processContext = &mut data.process_context;
            Self {
                processor,
                observed,
                fail_call,
                context_fault,
                inject_legacy,
                active_busy,
                flush_fault,
                data: Some(data),
                activation: BusActivationState {
                    audio_outputs: vec![true],
                    event_inputs: vec![
                        EventBusActivation {
                            role: NativeEventBusRole::Main,
                            channel_count: 16,
                            active: true,
                        },
                        EventBusActivation {
                            role: NativeEventBusRole::Auxiliary,
                            channel_count: 1,
                            active: true,
                        },
                    ],
                    event_outputs: [
                        (NativeEventBusRole::Main, true),
                        (NativeEventBusRole::Auxiliary, false),
                        (NativeEventBusRole::Auxiliary, true),
                    ]
                    .into_iter()
                    .map(|(role, active)| EventBusActivation {
                        role,
                        channel_count: 16,
                        active,
                    })
                    .collect(),
                    event_readiness: Some(Ok(())),
                    ..BusActivationState::default()
                },
                handler: None,
                parameters: Vec::with_capacity(4),
                input,
                output,
                chunks: Vec::with_capacity(4096),
                gui: Arc::new(Mutex::new(Vec::new())),
                feedback: Arc::new(ArrayQueue::new(16)),
                emitted: Arc::new(ArrayQueue::new(16)),
                deferred: ArrayQueue::new(16),
                host: super::super::com_implementations::create_host_application(),
                midi_mapping: MidiMappingCache::default(),
            }
        }
        fn fields(&mut self) -> PluginProcessFields<'_> {
            PluginProcessFields {
                processor: &self.processor,
                midi_mapping: &self.midi_mapping,
                is_active: true,
                is_processing: true,
                sample_rate: 48_000.0,
                block_size: 4,
                process_data: &mut self.data,
                bus_activation: &self.activation,
                component_handler: &self.handler,
                pending_param_changes: &mut self.parameters,
                input_events: &self.input,
                output_events: &self.output,
                chunk_events: &mut self.chunks,
                gui_param_changes_for_host: &self.gui,
                output_param_feedback: &self.feedback,
                output_events_owned: &self.emitted,
                deferred_controller_sync: &self.deferred,
                host_app: &self.host,
            }
        }
        fn run(&mut self, buffers: &mut BusAudioBuffers, notes: &[PluginEvent]) -> Result<()> {
            std::thread::scope(|scope| {
                let mut fields = self.fields();
                scope
                    .spawn(move || fields.process_bus_audio_with_note_events(buffers, notes))
                    .join()
                    .expect("actual scoped processing thread")
            })
        }
    }
    fn buffers(frames: usize) -> BusAudioBuffers {
        BusAudioBuffers::new(
            &AudioBusLayout {
                inputs: vec![],
                outputs: vec![AudioBusConfig {
                    channel_count: 1,
                    active: true,
                }],
            },
            frames,
            48_000.0,
        )
    }
    fn on(offset: i32, id: i32) -> PluginEvent {
        PluginEvent {
            bus_index: 0,
            sample_offset: offset,
            ppq_position: 0.0,
            flags: 0,
            data: PluginEventData::NoteOn {
                channel: 2,
                pitch: 60,
                tuning: 0.25,
                velocity: 0.0,
                length: 0,
                note_id: id,
            },
        }
    }
    fn off(offset: i32, id: i32) -> PluginEvent {
        PluginEvent {
            bus_index: 0,
            sample_offset: offset,
            ppq_position: 0.0,
            flags: 0,
            data: PluginEventData::NoteOff {
                channel: 2,
                pitch: 60,
                tuning: 0.25,
                velocity: 0.5,
                note_id: id,
            },
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum WindowPath {
        Flat,
        Buses,
        ScopedNotes,
    }

    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn processing_role_activity_preserves_only_supplied_context_and_honors_requirements() {
        use crate::plugin::PluginProcessingRole;
        use IProcessContextRequirements_::Flags_ as R;
        use ProcessContext_::StatesAndFlags_ as S;
        let mut fixture = Fixture::new();
        for requirements in [
            None,
            Some(
                R::kNeedTransportState as u32
                    | R::kNeedTempo as u32
                    | R::kNeedProjectTimeMusic as u32,
            ),
            Some(R::kNeedTempo as u32),
        ] {
            fixture.data.as_mut().unwrap().process_context_requirements = requirements;
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    crate::audio::ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    crate::audio::ProcessMusicalReference::new(0, 1, 1, 2).unwrap(),
                )
                .unwrap();
            let baseline = context_facts(&fixture.data.as_ref().unwrap().process_context);
            for playing in [true, false, true] {
                fixture.fields().set_process_playing(playing).unwrap();
                let actual = context_facts(&fixture.data.as_ref().unwrap().process_context);
                assert_eq!(&actual[1..], &baseline[1..]);
                let requested = requirements.is_none_or(|r| r & R::kNeedTransportState as u32 != 0);
                assert_eq!(actual[0] & S::kPlaying as u64 != 0, playing && requested);
                assert_eq!(actual[0] & !(S::kPlaying as u64), baseline[0]);
                assert_eq!(actual[0] & S::kTimeSigValid as u64, 0);
            }
            fixture
                .fields()
                .set_process_timeline_context(crate::audio::ProcessTimelineContext {
                    sample_position: 91,
                    sample_rate: 48_000,
                })
                .unwrap();
            assert_eq!(fixture.data.as_ref().unwrap().process_context.state, 0);
        }
        let before = context_facts(&fixture.data.as_ref().unwrap().process_context);
        {
            let mut fields = fixture.fields();
            fields.is_processing = false;
            assert!(matches!(
                fields.set_process_playing(true),
                Err(Error::NotProcessing)
            ));
        }
        assert_eq!(
            context_facts(&fixture.data.as_ref().unwrap().process_context),
            before
        );
        fixture.data = None;
        assert!(matches!(
            fixture.fields().set_process_playing(true),
            Err(Error::NotProcessing)
        ));
    }

    fn run_sample_window(
        fixture: &mut Fixture,
        path: WindowPath,
        frames: usize,
    ) -> (Result<()>, Vec<f32>) {
        match path {
            WindowPath::Flat => {
                let mut pcm = AudioBuffers::new(0, 1, frames, 48_000.0);
                pcm.outputs[0].fill(93.0);
                let result = fixture
                    .fields()
                    .process_buffer_view(&mut CallerAudioBuffers::Flat(&mut pcm));
                (result, pcm.outputs.remove(0))
            }
            WindowPath::Buses | WindowPath::ScopedNotes => {
                let mut pcm = buffers(frames);
                pcm.outputs[0].channels[0].fill(93.0);
                let result = match path {
                    WindowPath::Buses => fixture.fields().process_bus_audio(&mut pcm),
                    WindowPath::ScopedNotes => {
                        fixture.run(&mut pcm, &[on(0, 71), off((frames - 1) as i32, 71)])
                    }
                    WindowPath::Flat => unreachable!(),
                };
                (result, pcm.outputs.remove(0).channels.remove(0))
            }
        }
    }

    // All fields of the pinned SDK POD, without reading uninitialized padding.
    fn context_facts(ctx: &ProcessContext) -> [u64; 19] {
        [
            ctx.state as u64,
            ctx.sampleRate.to_bits(),
            ctx.projectTimeSamples as u64,
            ctx.systemTime as u64,
            ctx.continousTimeSamples as u64,
            ctx.projectTimeMusic.to_bits(),
            ctx.barPositionMusic.to_bits(),
            ctx.cycleStartMusic.to_bits(),
            ctx.cycleEndMusic.to_bits(),
            ctx.tempo.to_bits(),
            ctx.timeSigNumerator as u64,
            ctx.timeSigDenominator as u64,
            ctx.chord.keyNote as u64,
            ctx.chord.rootNote as u64,
            ctx.chord.chordMask as u64,
            ctx.smpteOffsetSubframes as u64,
            ctx.frameRate.framesPerSecond as u64,
            ctx.frameRate.flags as u64,
            ctx.samplesToNextClock as u64,
        ]
    }

    #[test]
    fn sample_window_overflow_preserves_context_queues_pcm_and_calls_no_processor() {
        use ProcessContext_::StatesAndFlags_ as S;
        for path in [WindowPath::Flat, WindowPath::Buses, WindowPath::ScopedNotes] {
            for continuous in [false, true] {
                let mut fixture = Fixture::new();
                let data = fixture.data.as_mut().unwrap();
                // First native chunk (4) would fit exactly; the complete 9-frame
                // window would overflow only in a later chunk. No prefix may run.
                data.process_context.projectTimeSamples =
                    if continuous { -17 } else { i64::MAX - 4 };
                data.process_context.continousTimeSamples = i64::MAX - 4;
                data.process_context.state = if continuous {
                    S::kContTimeValid as u32
                } else {
                    0
                };
                let context = context_facts(&data.process_context);
                fixture.parameters.push(ParameterChange {
                    id: 7,
                    value: 0.5,
                    sample_offset: 8,
                });
                fixture.gui.lock().unwrap().push((17, 0.25));
                fixture.output.events.lock().unwrap().push(off(0, 81));
                if !matches!(path, WindowPath::ScopedNotes) {
                    fixture.input.events.lock().unwrap().push(on(0, 91));
                    fixture.chunks.push(Some(off(0, 92)));
                }
                let input = fixture.input.events.lock().unwrap().clone();
                let output = fixture.output.events.lock().unwrap().clone();
                let chunks = fixture.chunks.clone();
                let input_owner = {
                    let owner = fixture.input.events.lock().unwrap();
                    (owner.as_ptr(), owner.capacity())
                };
                let chunk_owner = (fixture.chunks.as_ptr(), fixture.chunks.capacity());
                let parameter_owner = (fixture.parameters.as_ptr(), fixture.parameters.capacity());
                let (result, pcm) = run_sample_window(&mut fixture, path, 9);
                assert!(
                    matches!(
                        result,
                        Err(Error::NativeEvent(NativeEventError::InvalidFrames))
                    ),
                    "{path:?} continuous={continuous}: {result:?}"
                );
                assert_eq!(pcm, vec![93.0; 9]);
                assert_eq!(fixture.observed.lock().unwrap().calls, 0);
                assert_eq!(
                    context_facts(&fixture.data.as_ref().unwrap().process_context),
                    context
                );
                assert_eq!(*fixture.input.events.lock().unwrap(), input);
                assert_eq!(*fixture.output.events.lock().unwrap(), output);
                assert_eq!(fixture.chunks, chunks);
                assert_eq!(
                    (fixture.chunks.as_ptr(), fixture.chunks.capacity()),
                    chunk_owner
                );
                let owner = fixture.input.events.lock().unwrap();
                assert_eq!((owner.as_ptr(), owner.capacity()), input_owner);
                assert_eq!(
                    (fixture.parameters.as_ptr(), fixture.parameters.capacity()),
                    parameter_owner
                );
                assert_eq!(fixture.parameters.len(), 1);
                let parameter = &fixture.parameters[0];
                assert_eq!(
                    (
                        parameter.id,
                        parameter.value.to_bits(),
                        parameter.sample_offset
                    ),
                    (7, 0.5f64.to_bits(), 8)
                );
                assert_eq!(*fixture.gui.lock().unwrap(), [(17, 0.25)]);
            }
        }
    }

    #[test]
    fn changed_native_sample_context_fails_cleanly_without_replay_and_preserves_primary_error() {
        for fault in [1, 2] {
            for native_failure in [false, true] {
                let mut fixture = Fixture::new();
                fixture.context_fault.store(fault, Ordering::Relaxed);
                if native_failure {
                    fixture.fail_call.store(1, Ordering::Relaxed);
                }
                let context = &mut fixture.data.as_mut().unwrap().process_context;
                context.projectTimeSamples = -17;
                context.continousTimeSamples = -41;
                context.state = sdk_flag_bits::CONTINUOUS_TIME_VALID;
                fixture.parameters.push(ParameterChange {
                    id: 7,
                    value: 0.5,
                    sample_offset: 8,
                });
                let mut pcm = buffers(9);
                pcm.outputs[0].channels[0].fill(93.0);
                let result = fixture.run(&mut pcm, &[on(0, 71), off(8, 71)]);
                if native_failure {
                    assert!(
                        matches!(result, Err(Error::ProcessFailed(value)) if value == kResultFalse)
                    );
                } else {
                    assert!(matches!(
                        result,
                        Err(Error::NativeEvent(NativeEventError::InvalidFrames))
                    ));
                }
                assert_eq!(fixture.observed.lock().unwrap().frames, [4]);
                assert_eq!(pcm.outputs[0].channels[0], [93.0; 9]);
                let context = &fixture.data.as_ref().unwrap().process_context;
                assert_eq!(
                    context.projectTimeSamples,
                    if fault == 1 { i64::MAX } else { -17 }
                );
                assert_eq!(
                    context.continousTimeSamples,
                    if fault == 2 { i64::MAX } else { -41 }
                );
                assert!(fixture.input.events.lock().unwrap().is_empty());
                assert!(fixture.chunks.is_empty());
                assert!(fixture.parameters.is_empty());
                fixture.context_fault.store(0, Ordering::Relaxed);
                fixture.fail_call.store(0, Ordering::Relaxed);
                fixture
                    .fields()
                    .set_process_timeline_context(crate::audio::ProcessTimelineContext {
                        sample_position: 100,
                        sample_rate: 48_000,
                    })
                    .unwrap();
                fixture.run(&mut buffers(4), &[]).unwrap();
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(observed.frames, [4, 4]);
                assert!(
                    observed.received[1].is_empty(),
                    "failed window's later Note must not replay"
                );
                assert_eq!(observed.positions[1], (100, 0, 0));
            }
        }
    }

    #[test]
    fn signed_sample_windows_keep_negative_partial_chunks_and_maximum_exclusive_end() {
        use ProcessContext_::StatesAndFlags_ as S;
        for path in [WindowPath::Flat, WindowPath::Buses, WindowPath::ScopedNotes] {
            for start in [-17, i64::MAX - 9] {
                let mut fixture = Fixture::new();
                let context = &mut fixture.data.as_mut().unwrap().process_context;
                context.projectTimeSamples = start;
                context.continousTimeSamples = -41;
                context.state = S::kContTimeValid as u32;
                let (result, pcm) = run_sample_window(&mut fixture, path, 9);
                result.unwrap();
                assert_eq!(pcm, [0.25, 0.25, 0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.75]);
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(observed.frames, [4, 4, 1]);
                assert_eq!(
                    observed.positions,
                    [
                        (start, -41, S::kContTimeValid as u32),
                        (start + 4, -37, S::kContTimeValid as u32),
                        (start + 8, -33, S::kContTimeValid as u32),
                    ]
                );
                let context = &fixture.data.as_ref().unwrap().process_context;
                assert_eq!(context.projectTimeSamples, start + 9);
                assert_eq!(context.continousTimeSamples, -32);
            }
        }
    }

    #[test]
    fn unavailable_continuous_time_is_ignored_and_legacy_zero_flush_keeps_maximum_position() {
        for path in [WindowPath::Flat, WindowPath::Buses, WindowPath::ScopedNotes] {
            let mut fixture = Fixture::new();
            let context = &mut fixture.data.as_mut().unwrap().process_context;
            context.projectTimeSamples = -17;
            context.continousTimeSamples = i64::MAX;
            let (result, _) = run_sample_window(&mut fixture, path, 9);
            result.unwrap();
            let context = &fixture.data.as_ref().unwrap().process_context;
            assert_eq!(context.projectTimeSamples, -8);
            assert_eq!(context.continousTimeSamples, i64::MAX);
            assert_eq!(context.state, 0);
        }
        for path in [WindowPath::Flat, WindowPath::Buses] {
            let mut fixture = Fixture::new();
            fixture
                .data
                .as_mut()
                .unwrap()
                .process_context
                .projectTimeSamples = i64::MAX;
            let (result, pcm) = run_sample_window(&mut fixture, path, 0);
            result.unwrap();
            assert!(pcm.is_empty());
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(observed.frames, [0]);
            assert_eq!(observed.positions, [(i64::MAX, 0, 0)]);
            assert_eq!(
                fixture
                    .data
                    .as_ref()
                    .unwrap()
                    .process_context
                    .projectTimeSamples,
                i64::MAX
            );
        }
    }

    #[test]
    fn checked_note_scoped_native_events_span_chunks_keep_original_tuple_and_equal_offsets() {
        let mut fixture = Fixture::new();
        let mut output = buffers(9);
        fixture
            .run(&mut output, &[on(1, 71), on(1, 72), off(4, 71), off(8, 72)])
            .unwrap();
        assert_eq!(fixture.observed.lock().unwrap().frames, [4, 4, 1]);
        assert_eq!(
            fixture.observed.lock().unwrap().received,
            [
                vec![(1, 0, 71, 2, 60, 0), (1, 0, 72, 2, 60, 0)],
                vec![(0, 0, 71, 2, 60, 0.5f32.to_bits())],
                vec![(0, 0, 72, 2, 60, 0.5f32.to_bits())],
            ]
        );
        assert_eq!(
            output.outputs[0].channels[0],
            [0.25, 0.25, 0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.75]
        );
        assert!(fixture.input.events.lock().unwrap().is_empty());
        assert!(fixture.chunks.is_empty());
    }

    #[test]
    fn checked_note_second_chunk_failure_clears_remaining_input_and_does_not_replay() {
        let mut fixture = Fixture::new();
        fixture.fail_call.store(2, Ordering::Relaxed);
        fixture.parameters.push(ParameterChange {
            id: 7,
            value: 0.5,
            sample_offset: 8,
        });
        let mut output = buffers(9);
        output.outputs[0].channels[0].fill(93.0);
        assert!(
            matches!(fixture.run(&mut output, &[on(1, 71), off(4, 71), on(8, 72)]),
            Err(Error::ProcessFailed(result)) if result == kResultFalse)
        );
        assert_eq!(fixture.observed.lock().unwrap().frames, [4, 4]);
        assert_eq!(
            output.outputs[0].channels[0],
            [0.25, 0.25, 0.25, 0.25, 93.0, 93.0, 93.0, 93.0, 93.0]
        );
        assert!(fixture.input.events.lock().unwrap().is_empty());
        assert!(fixture.chunks.is_empty());
        assert!(fixture.parameters.is_empty());
        fixture.run(&mut buffers(4), &[]).unwrap();
        assert!(fixture.observed.lock().unwrap().received[2].is_empty());
    }

    #[test]
    fn checked_note_late_bad_event_refuses_before_pcm_parameters_or_native_call_change() {
        let mut fixture = Fixture::new();
        fixture.parameters.push(ParameterChange {
            id: 7,
            value: 0.5,
            sample_offset: 0,
        });
        let mut output = buffers(9);
        output.outputs[0].channels[0].fill(93.0);
        assert!(matches!(
            fixture.run(&mut output, &[on(0, 71), off(9, 71)]),
            Err(Error::NativeEvent(NativeEventError::InvalidEvent {
                index: 1
            }))
        ));
        assert_eq!(output.outputs[0].channels[0], vec![93.0; 9]);
        assert_eq!(fixture.parameters.len(), 1);
        assert!(fixture.input.events.lock().unwrap().is_empty());
        assert!(fixture.chunks.is_empty());
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
    }

    #[test]
    fn checked_note_bad_audio_window_preserves_all_input_and_parameter_owners() {
        let mut fixture = Fixture::new();
        fixture.parameters.push(ParameterChange {
            id: 7,
            value: 0.5,
            sample_offset: 0,
        });
        for case in 0..4 {
            let mut output = buffers(9);
            output.outputs[0].channels[0].fill(93.0);
            match case {
                0 => output.block_size = 8,
                1 => output.sample_rate = 44_100.0,
                2 => output.block_size = 0,
                _ => output.outputs[0].active = false,
            }
            assert!(matches!(
                fixture.run(&mut output, &[on(0, 71)]),
                Err(Error::NativeEvent(_))
            ));
            assert_eq!(output.outputs[0].channels[0], vec![93.0; 9]);
            assert_eq!(fixture.parameters.len(), 1);
            assert!(fixture.input.events.lock().unwrap().is_empty());
            assert!(fixture.chunks.is_empty());
        }
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
    }

    #[test]
    fn checked_note_capacity_legacy_and_poison_refusals_preserve_pcm_and_parameters() {
        for case in 0..4 {
            let mut fixture = Fixture::new();
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.5,
                sample_offset: 0,
            });
            let mut notes = vec![on(0, 1)];
            match case {
                0 => notes = vec![on(0, 1); 4097],
                1 => fixture.chunks = Vec::new(),
                2 => fixture.input.add_event(on(2, 77)),
                _ => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _guard = fixture.input.events.lock().unwrap();
                        panic!("owned preflight poison");
                    }));
                }
            }
            let mut output = buffers(9);
            output.outputs[0].channels[0].fill(93.0);
            let error = fixture.run(&mut output, &notes).unwrap_err();
            let expected = match case {
                0 | 1 => NativeEventError::Capacity,
                2 => NativeEventError::PendingEvents,
                _ => NativeEventError::StoragePoisoned,
            };
            assert!(matches!(error,Error::NativeEvent(actual) if actual==expected));
            assert_eq!(output.outputs[0].channels[0], vec![93.0; 9]);
            assert_eq!(fixture.parameters.len(), 1);
            assert_eq!(fixture.parameters[0].id, 7);
            assert_eq!(fixture.parameters[0].value.to_bits(), 0.5f64.to_bits());
            assert_eq!(fixture.parameters[0].sample_offset, 0);
            assert!(fixture.chunks.is_empty());
            let queue = fixture
                .input
                .events
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if case == 2 {
                assert_eq!(*queue, [on(2, 77)]);
            } else {
                assert!(queue.is_empty());
            }
            assert_eq!(fixture.observed.lock().unwrap().calls, 0);
        }
    }

    #[test]
    fn checked_note_requires_same_owner_prepared_readiness_and_does_not_invent_it() {
        let mut fixture = Fixture::new();
        for readiness in [
            None,
            Some(Err(NativeEventError::TopologyChanged {
                direction: crate::audio::BusDirection::Input,
            })),
        ] {
            fixture.activation.event_readiness = readiness;
            assert!(matches!(
                fixture.run(&mut buffers(4), &[on(0, 1)]),
                Err(Error::NativeEvent(_))
            ));
        }
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
        fixture.activation.event_readiness = Some(Ok(()));
        fixture.run(&mut buffers(4), &[on(0, 1)]).unwrap();
        assert_eq!(fixture.observed.lock().unwrap().calls, 1);
    }

    #[test]
    fn checked_note_scalar_subset_and_direction_local_channel_bounds_are_explicit() {
        let fixture = Fixture::new();
        for case in 0..13 {
            let mut event = on(0, 71);
            match case {
                0 => event.bus_index = -1,
                1 => event.bus_index = 2,
                2 => event.sample_offset = -1,
                3 => event.sample_offset = 9,
                4 => event.ppq_position = f64::NAN,
                5 => event.flags = 2,
                6 => {
                    if let PluginEventData::NoteOn { note_id, .. } = &mut event.data {
                        *note_id = -1;
                    }
                }
                7 => {
                    if let PluginEventData::NoteOn { velocity, .. } = &mut event.data {
                        *velocity = f32::NAN;
                    }
                }
                8 => {
                    if let PluginEventData::NoteOn { tuning, .. } = &mut event.data {
                        *tuning = f32::INFINITY;
                    }
                }
                9 => {
                    if let PluginEventData::NoteOn { length, .. } = &mut event.data {
                        *length = -1;
                    }
                }
                10 => {
                    if let PluginEventData::NoteOn { pitch, .. } = &mut event.data {
                        *pitch = 128;
                    }
                }
                11 => {
                    if let PluginEventData::NoteOn { channel, .. } = &mut event.data {
                        *channel = 16;
                    }
                }
                _ => event.bus_index = 1, // channel2 does not fit this actual one-channel bus.
            }
            assert!(
                matches!(
                    validate_checked_note_events(
                        &[event],
                        9,
                        &fixture.activation.event_inputs,
                        false,
                    ),
                    Err(Error::NativeEvent(NativeEventError::InvalidEvent {
                        index: 0
                    }))
                ),
                "case {case}"
            );
        }
        assert!(matches!(
            validate_checked_note_events(
                &[on(3, 1), off(2, 1)],
                9,
                &fixture.activation.event_inputs,
                false,
            ),
            Err(Error::NativeEvent(NativeEventError::EventOrder {
                index: 1
            }))
        ));
        validate_checked_note_events(
            &[on(0, 1), off(0, 1)],
            9,
            &fixture.activation.event_inputs,
            false,
        )
        .unwrap();
    }

    #[test]
    fn checked_scalar_expression_batch_requires_exact_ids_and_admitted_values() {
        let fixture = Fixture::new();
        let expression = |offset, type_id, note_id, value| PluginEvent {
            sample_offset: offset,
            data: PluginEventData::NoteExpressionValue {
                type_id,
                note_id,
                value,
            },
            ..on(offset, note_id)
        };
        let inputs = &fixture.activation.event_inputs;
        let tuning = crate::midi::NoteExpressionType::Tuning.type_id();
        let valid = expression(4, tuning, 71, 0.5);
        validate_checked_note_events(&[on(4, 71), valid.clone(), off(5, 71)], 9, inputs, true)
            .unwrap();
        assert!(matches!(
            validate_checked_note_events(&[valid.clone()], 9, inputs, false),
            Err(Error::InterfaceNotConsumed(
                crate::PluginInterface::NoteExpressionController
            ))
        ));
        assert!(matches!(
            validate_checked_note_events(&[valid, expression(3, tuning, 71, 0.5)], 9, inputs, true,),
            Err(Error::NativeEvent(NativeEventError::EventOrder {
                index: 1
            }))
        ));
        for invalid in [
            expression(4, u32::MAX, 71, 0.5),
            expression(4, tuning, -1, 0.5),
            expression(4, tuning, 71, f64::NAN),
            expression(4, tuning, 71, -0.01),
            expression(4, tuning, 71, 1.01),
        ] {
            assert!(matches!(
                validate_checked_note_events(&[on(0, 71), invalid], 9, inputs, true),
                Err(Error::NativeEvent(NativeEventError::InvalidEvent {
                    index: 1
                }))
            ));
        }
    }

    #[test]
    fn checked_scalar_expression_keeps_its_native_chunk_offset_with_or_without_ppq() {
        for anchored in [false, true] {
            let mut fixture = Fixture::new();
            let reference = crate::audio::ProcessMusicalReference::new(0, 1, 1, 2).unwrap();
            if anchored {
                fixture
                    .fields()
                    .install_musical_timeline_context(
                        crate::audio::ProcessTimelineContext {
                            sample_position: -12,
                            sample_rate: 48_000,
                        },
                        reference,
                    )
                    .unwrap();
            }
            let type_id = crate::midi::NoteExpressionType::Tuning.type_id();
            let value = 0.527;
            let expression = PluginEvent {
                data: PluginEventData::NoteExpressionValue {
                    type_id,
                    note_id: 71,
                    value,
                },
                ..on(5, 71)
            };
            fixture
                .run(&mut buffers(9), &[on(0, 71), expression])
                .unwrap();
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(
                observed.received_expressions,
                [vec![], vec![(1, 0, type_id, 71, value.to_bits())], vec![]],
            );
            let ppq = if anchored {
                reference.quarter_notes_at(-7, 48_000).unwrap()
            } else {
                on(5, 71).ppq_position
            };
            assert_eq!(observed.event_ppq[1], [ppq.to_bits()]);
        }
    }

    #[derive(Default)]
    struct ComponentObservations {
        input_counts: usize,
        output_counts: usize,
        metadata_queries: usize,
        bus_activations: Vec<(i32, i32, bool)>,
        component_activations: Vec<bool>,
    }
    struct ComponentProbe {
        observed: Mutex<ComponentObservations>,
        deactivate_result: std::sync::atomic::AtomicI32,
        reactivate_result: std::sync::atomic::AtomicI32,
        next_input_count: std::sync::atomic::AtomicI32,
        channels: std::sync::atomic::AtomicI32,
    }
    struct Component(Arc<ComponentProbe>);
    impl Class for Component {
        type Interfaces = (IComponent,);
    }
    impl IPluginBaseTrait for Component {
        unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
            kResultOk
        }
        unsafe fn terminate(&self) -> tresult {
            kResultOk
        }
    }
    impl IComponentTrait for Component {
        unsafe fn getControllerClassId(&self, _: *mut TUID) -> tresult {
            kNotImplemented
        }
        unsafe fn setIoMode(&self, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getBusCount(&self, media: i32, direction: i32) -> i32 {
            assert_eq!(media, kEvent as i32);
            let mut observed = self.0.observed.lock().unwrap();
            if direction != kInput as i32 {
                observed.output_counts += 1;
                return 0;
            }
            observed.input_counts += 1;
            if observed.input_counts == 1 {
                2
            } else {
                self.0.next_input_count.load(Ordering::Relaxed)
            }
        }
        unsafe fn getBusInfo(
            &self,
            media: i32,
            direction: i32,
            index: i32,
            info: *mut BusInfo,
        ) -> tresult {
            self.0.observed.lock().unwrap().metadata_queries += 1;
            if media != kEvent as i32 || direction != kInput as i32 || !(0..32).contains(&index) {
                return kResultFalse;
            }
            let info = unsafe { &mut *info };
            *info = unsafe { std::mem::zeroed() };
            info.name[..3].copy_from_slice(&[u16::from(b'R'), u16::from(b'o'), u16::from(b'w')]);
            info.mediaType = media;
            info.direction = direction;
            info.channelCount = self.0.channels.load(Ordering::Relaxed);
            info.busType = if index == 0 {
                BusTypes_::kMain as i32
            } else {
                BusTypes_::kAux as i32
            };
            kResultOk
        }
        unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
            kNotImplemented
        }
        unsafe fn activateBus(&self, media: i32, direction: i32, index: i32, state: u8) -> tresult {
            assert_eq!(media, kEvent as i32);
            self.0
                .observed
                .lock()
                .unwrap()
                .bus_activations
                .push((direction, index, state != 0));
            kResultOk
        }
        unsafe fn setActive(&self, state: u8) -> tresult {
            self.0
                .observed
                .lock()
                .unwrap()
                .component_activations
                .push(state != 0);
            if state == 0 {
                self.0.deactivate_result.load(Ordering::Relaxed)
            } else {
                self.0.reactivate_result.load(Ordering::Relaxed)
            }
        }
        unsafe fn setState(&self, _: *mut IBStream) -> tresult {
            kResultOk
        }
        unsafe fn getState(&self, _: *mut IBStream) -> tresult {
            kResultOk
        }
    }
    struct EventControl {
        component: ComPtr<IComponent>,
        probe: Arc<ComponentProbe>,
        activation: BusActivationState,
        active: bool,
        host: ComWrapper<HostApplication>,
    }
    impl EventControl {
        fn new() -> Self {
            let probe = Arc::new(ComponentProbe {
                observed: Mutex::new(ComponentObservations::default()),
                deactivate_result: std::sync::atomic::AtomicI32::new(kResultOk),
                reactivate_result: std::sync::atomic::AtomicI32::new(kResultOk),
                next_input_count: std::sync::atomic::AtomicI32::new(2),
                channels: std::sync::atomic::AtomicI32::new(16),
            });
            let component = ComWrapper::new(Component(Arc::clone(&probe)))
                .to_com_ptr::<IComponent>()
                .unwrap();
            Self {
                component,
                probe,
                active: true,
                activation: BusActivationState {
                    event_inputs: vec![
                        EventBusActivation {
                            role: NativeEventBusRole::Main,
                            channel_count: 16,
                            active: true,
                        },
                        EventBusActivation {
                            role: NativeEventBusRole::Auxiliary,
                            channel_count: 16,
                            active: false,
                        },
                    ],
                    event_readiness: Some(Ok(())),
                    ..BusActivationState::default()
                },
                host: super::super::com_implementations::create_host_application(),
            }
        }
        fn activate(&mut self, index: i32) -> Result<()> {
            activate_checked_event_bus(
                &self.component,
                &self.host,
                &mut self.activation,
                &mut self.active,
                crate::audio::BusDirection::Input,
                index,
                true,
            )
        }
    }

    #[test]
    fn primitive_event_census_matches_the_name_collector_and_preserves_zero_channels() {
        let mut fixture = EventControl::new();
        fixture.probe.channels.store(0, Ordering::Relaxed);
        for row in &mut fixture.activation.event_inputs {
            row.channel_count = 0;
        }
        let named = census_native_event_buses(&fixture.component, &fixture.activation).unwrap();
        assert!(named.outputs.is_empty());
        assert_eq!(named.inputs.len(), 2);
        assert!(named.inputs.iter().all(|row| row.name == "Row"));
        let mut rows = [None; 2];
        walk_native_event_bus_constraints(
            &fixture.component,
            &fixture.activation,
            &mut |direction, index, role, channels, default, active| {
                assert_eq!(direction, crate::audio::BusDirection::Input);
                rows[index] = Some((role, channels, default, active));
                Ok(())
            },
        )
        .unwrap();
        for (index, row) in named.inputs.iter().enumerate() {
            assert_eq!(
                rows[index],
                Some((
                    row.role,
                    row.channel_count,
                    row.default_active,
                    row.host_active
                ))
            );
        }
        let observed = fixture.probe.observed.lock().unwrap();
        assert_eq!(
            (
                observed.input_counts,
                observed.output_counts,
                observed.metadata_queries
            ),
            (2, 2, 4)
        );
        assert!(observed.bus_activations.is_empty() && observed.component_activations.is_empty());
    }

    #[test]
    fn primitive_event_census_callback_failure_stops_before_later_rows_or_directions() {
        let fixture = EventControl::new();
        let mut visits = 0;
        let result = walk_native_event_bus_constraints(
            &fixture.component,
            &fixture.activation,
            &mut |_, index, _, _, _, _| {
                visits += 1;
                assert_eq!(index, 0);
                Err(Error::NotProcessing)
            },
        );
        assert!(matches!(result, Err(Error::NotProcessing)));
        assert_eq!(visits, 1);
        let observed = fixture.probe.observed.lock().unwrap();
        assert_eq!(
            (
                observed.input_counts,
                observed.output_counts,
                observed.metadata_queries
            ),
            (1, 0, 1)
        );
    }

    #[test]
    fn primitive_event_census_keeps_count_bounds_before_begin_and_late_topology_refusal() {
        for count in [-1, 33] {
            let fixture = EventControl::new();
            fixture.probe.observed.lock().unwrap().input_counts = 1;
            fixture
                .probe
                .next_input_count
                .store(count, Ordering::Relaxed);
            let mut began = false;
            let result = walk_native_event_bus_direction(
                &fixture.component,
                crate::audio::BusDirection::Input,
                &fixture.activation.event_inputs,
                |_| {
                    began = true;
                    Ok(())
                },
                |_, _, _, _, _, _| panic!("invalid count cannot reach a row"),
            );
            assert!(
                matches!(result, Err(Error::NativeEvent(NativeEventError::BusCount { count: actual, .. })) if actual == count)
            );
            assert!(!began);
            assert_eq!(fixture.probe.observed.lock().unwrap().metadata_queries, 0);
        }
        for count in [0, 32] {
            let mut fixture = EventControl::new();
            fixture.probe.observed.lock().unwrap().input_counts = 1;
            fixture
                .probe
                .next_input_count
                .store(count, Ordering::Relaxed);
            fixture
                .activation
                .event_inputs
                .resize_with(count as usize, || EventBusActivation {
                    role: NativeEventBusRole::Auxiliary,
                    channel_count: 16,
                    active: false,
                });
            let mut visits = 0;
            walk_native_event_bus_constraints(
                &fixture.component,
                &fixture.activation,
                &mut |direction, index, _, _, _, _| {
                    assert_eq!(direction, crate::audio::BusDirection::Input);
                    assert_eq!(index, visits);
                    visits += 1;
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(visits, count as usize);
        }
        let mut fixture = EventControl::new();
        fixture.activation.event_inputs[1].channel_count = 17;
        let mut visits = 0;
        let result = walk_native_event_bus_constraints(
            &fixture.component,
            &fixture.activation,
            &mut |_, _, _, _, _, _| {
                visits += 1;
                Ok(())
            },
        );
        assert!(matches!(
            result,
            Err(Error::NativeEvent(NativeEventError::TopologyChanged {
                direction: crate::audio::BusDirection::Input,
            }))
        ));
        assert_eq!(
            visits, 1,
            "late failure leaves only caller-local partial results"
        );
        assert_eq!(fixture.probe.observed.lock().unwrap().output_counts, 0);
    }

    #[test]
    fn checked_event_activation_never_widens_a_validated_count_with_a_second_query() {
        let mut fixture = EventControl::new();
        fixture.probe.next_input_count.store(3, Ordering::Relaxed);
        assert!(matches!(
            fixture.activate(2),
            Err(Error::NativeEvent(NativeEventError::BusIndex {
                index: 2,
                count: 2,
                ..
            }))
        ));
        let observed = fixture.probe.observed.lock().unwrap();
        assert_eq!(
            observed.input_counts, 1,
            "second count would report3 and admit an unprepared index"
        );
        assert!(observed.bus_activations.is_empty());
        assert!(observed.component_activations.is_empty());
        assert!(fixture.active);
        assert!(!fixture.activation.event_inputs[1].active);
        assert!(fixture.activation.event_readiness.is_none());
    }

    #[test]
    fn checked_event_deactivate_refusal_keeps_active_state_and_never_calls_activate_bus() {
        let mut fixture = EventControl::new();
        fixture
            .probe
            .deactivate_result
            .store(kResultFalse, Ordering::Relaxed);
        assert!(matches!(fixture.activate(1),Err(Error::NativeEvent(
            NativeEventError::ComponentActivation {active:false,result}
        )) if result==kResultFalse));
        let observed = fixture.probe.observed.lock().unwrap();
        assert_eq!(observed.component_activations, [false]);
        assert!(observed.bus_activations.is_empty());
        assert!(
            fixture.active,
            "failed deactivate is not an inactive component"
        );
        assert!(!fixture.activation.event_inputs[1].active);
        assert!(fixture.activation.event_readiness.is_none());
    }

    #[test]
    fn checked_event_reactivate_refusal_retains_only_the_real_bus_ack_and_never_grants_ready() {
        let mut fixture = EventControl::new();
        fixture
            .probe
            .reactivate_result
            .store(kResultFalse, Ordering::Relaxed);
        assert!(matches!(fixture.activate(1),Err(Error::NativeEvent(
            NativeEventError::ComponentActivation {active:true,result}
        )) if result==kResultFalse));
        let observed = fixture.probe.observed.lock().unwrap();
        assert_eq!(observed.component_activations, [false, true]);
        assert_eq!(observed.bus_activations, [(kInput as i32, 1, true)]);
        assert!(!fixture.active);
        assert!(
            fixture.activation.event_inputs[1].active,
            "activateBus actually acknowledged"
        );
        assert!(fixture.activation.event_readiness.is_none());
    }

    #[test]
    fn checked_event_zero_channels_remain_declared_without_fabricating_a_note_channel() {
        let mut fixture = EventControl::new();
        fixture.probe.channels.store(0, Ordering::Relaxed);
        for bus in &mut fixture.activation.event_inputs {
            bus.channel_count = 0;
        }
        let info = census_native_event_buses(&fixture.component, &fixture.activation).unwrap();
        assert_eq!(info.inputs.len(), 2);
        assert_eq!(info.inputs[0].channel_count, 0);
        assert!(matches!(
            validate_checked_note_events(&[on(0, 1)], 4, &fixture.activation.event_inputs, false),
            Err(Error::NativeEvent(NativeEventError::InvalidEvent {
                index: 0
            }))
        ));
        validate_checked_note_events(&[], 4, &fixture.activation.event_inputs, false).unwrap();
    }

    #[test]
    fn checked_note_count_refuses_before_even_the_first_invalid_event_is_inspected() {
        let fixture = Fixture::new();
        let oversized = vec![on(99, 1); 4097];
        assert!(matches!(
            validate_checked_note_events(&oversized, 4, &fixture.activation.event_inputs, false),
            Err(Error::NativeEvent(NativeEventError::Capacity))
        ));
    }

    #[test]
    fn checked_event_census_count_and_native_direction_fields_are_bounded() {
        use crate::audio::BusDirection::{Input, Output};
        assert_eq!(bounded_event_count(Input, 32).unwrap(), 32);
        for count in [-1, 33, i32::MAX] {
            assert!(matches!(
                bounded_event_count(Input, count),
                Err(Error::NativeEvent(NativeEventError::BusCount { .. }))
            ));
        }
        let mut info: BusInfo = unsafe { std::mem::zeroed() };
        info.mediaType = kEvent as i32;
        info.direction = kInput as i32;
        info.channelCount = 16;
        info.busType = BusTypes_::kMain as i32;
        assert_eq!(
            checked_event_bus_info(Input, 0, kResultOk, &info).unwrap(),
            (NativeEventBusRole::Main, 16)
        );
        assert!(matches!(
            checked_event_bus_info(Output, 0, kResultOk, &info),
            Err(Error::NativeEvent(NativeEventError::BusMetadata { .. }))
        ));
        info.mediaType = kAudio as i32;
        assert!(checked_event_bus_info(Input, 0, kResultOk, &info).is_err());
    }

    #[test]
    fn anchored_musical_native_chunks_keep_absolute_reference_and_exact_rounding() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        use ProcessContext_::StatesAndFlags_ as S;
        let valid = (S::kProjectTimeMusicValid | S::kTempoValid) as u32;
        for path in [WindowPath::Flat, WindowPath::Buses, WindowPath::ScopedNotes] {
            let mut fixture = Fixture::new();
            for start in [-17, i64::MAX - 32] {
                let reference = ProcessMusicalReference::new(start - 1, 48_000, 3, 4).unwrap();
                fixture
                    .fields()
                    .set_process_musical_timeline_context(
                        ProcessTimelineContext {
                            sample_position: start,
                            sample_rate: 48_000,
                        },
                        reference,
                    )
                    .unwrap();
                let before = fixture.observed.lock().unwrap().calls;
                // This slice observes process context only. An empty checked
                // batch supplies no invented Event.ppqPosition or Note claim.
                let result = if matches!(path, WindowPath::ScopedNotes) {
                    fixture.run(&mut buffers(9), &[])
                } else {
                    run_sample_window(&mut fixture, path, 9).0
                };
                result.unwrap();
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(&observed.frames[before..], [4, 4, 1]);
                assert_eq!(
                    &observed.positions[before..],
                    [
                        (start, 0, valid),
                        (start + 4, 0, valid),
                        (start + 8, 0, valid)
                    ]
                );
                for (row, quarter_bits) in observed.musical[before..].iter().zip([
                    0x3efd_208a_5a91_2e32, // 1/36000
                    0x3f22_3456_789a_bcdf, // 5/36000
                    0x3f30_624d_d2f1_a9fc, // 9/36000
                ]) {
                    assert_eq!(*row, [quarter_bits, 0x4054_0000_0000_0000, 0, 0, 0]);
                }
                drop(observed);
                let data = fixture.data.as_ref().unwrap();
                assert_eq!(data.musical_reference, Some(reference));
                assert_eq!(data.process_context.projectTimeSamples, start + 9);
                assert_eq!(
                    data.process_context.projectTimeMusic.to_bits(),
                    0x3f32_3456_789a_bcdf
                ); // 10/36000
            }
        }
    }

    #[test]
    fn native_chunk_output_events_use_the_callers_block_offsets() {
        let mut fixture = Fixture::new();
        fixture.flush_fault.store(1, Ordering::Relaxed);
        fixture.fields().process_bus_audio(&mut buffers(9)).unwrap();

        assert_eq!(fixture.observed.lock().unwrap().frames, [4, 4, 1]);
        let emitted: Vec<_> = std::iter::from_fn(|| fixture.emitted.pop())
            .map(|event| event.sample_offset)
            .collect();
        assert_eq!(emitted, [0, 4, 8]);

        fixture.output.reset_with([on(0, 1), on(1, 2)]);
        assert_eq!(
            fixture.output.collect_process_output(
                &fixture.emitted,
                i32::MAX as usize,
                2,
                |_| true,
                &mut None
            ),
            Err(crate::error::NativeOutputError::EventOffsetOverflow)
        );
        assert!(fixture.emitted.is_empty());
        fixture.output.require_collected_output().unwrap();
    }

    #[test]
    fn rejected_native_event_window_does_not_publish_prepared_parameter_feedback() {
        use crate::internal::automation_output::{
            AutomationOutput, NativeParameterOutput, OutputBounds,
        };
        let fixture = Fixture::new();
        let parameters = NativeParameterOutput::Prepared(
            AutomationOutput::new(OutputBounds::new(1, 1, 4).unwrap()).unwrap(),
        );
        parameters.prepare(4).unwrap();
        parameters.open();
        unsafe {
            let changes = vst3::ComRef::<IParameterChanges>::from_raw(parameters.as_ptr()).unwrap();
            let queue = vst3::ComRef::<IParamValueQueue>::from_raw(
                changes.addParameterData(&7, std::ptr::null_mut()),
            )
            .unwrap();
            assert_eq!(queue.addPoint(0, 0.75, std::ptr::null_mut()), kResultOk);
        }
        parameters.close();
        fixture.output.reset_with([on(4, 1)]);
        assert!(matches!(
            collect_process_output(
                &parameters,
                &fixture.output,
                &fixture.feedback,
                &fixture.emitted,
                0,
                4,
                &fixture.activation.event_outputs,
                true,
                &mut None,
            ),
            Err(Error::NativeOutput(
                crate::error::NativeOutputError::EventOffsetOutOfBlock { .. }
            ))
        ));
        assert!(fixture.feedback.is_empty());
        parameters.require_collected_output().unwrap();
    }

    #[test]
    fn native_output_event_batch_must_fit_its_own_chunk() {
        use crate::error::NativeOutputError;
        for (mode, offset) in [(5, -1), (6, 4)] {
            let mut fixture = Fixture::new();
            fixture.flush_fault.store(mode, Ordering::Relaxed);
            assert!(matches!(
                fixture.fields().process_bus_audio(&mut buffers(9)),
                Err(Error::NativeOutput(NativeOutputError::EventOffsetOutOfBlock {
                    offset: actual,
                    frames: 4,
                })) if actual == offset
            ));
            assert_eq!(fixture.observed.lock().unwrap().frames, [4]);
            assert!(fixture.emitted.is_empty());
            fixture.output.require_collected_output().unwrap();
        }
        let mut fixture = Fixture::new();
        fixture.flush_fault.store(7, Ordering::Relaxed);
        fixture.fields().process_bus_audio(&mut buffers(9)).unwrap();
        let emitted: Vec<_> = std::iter::from_fn(|| fixture.emitted.pop())
            .map(|event| event.sample_offset)
            .collect();
        assert_eq!(emitted, [0, 3, 4, 7, 8, 8]);
    }

    #[test]
    fn native_event_output_rejects_absent_and_inactive_buses_without_renumbering() {
        use crate::error::NativeOutputError;
        for (mode, index) in [(8, -1), (9, 1), (10, 3)] {
            let mut fixture = Fixture::new();
            fixture.flush_fault.store(mode, Ordering::Relaxed);
            assert!(matches!(
                fixture.fields().process_bus_audio(&mut buffers(4)),
                Err(Error::NativeOutput(NativeOutputError::EventBusNotActive { bus_index })) if bus_index == index
            ));
            assert!(fixture.emitted.is_empty());
            fixture.output.require_collected_output().unwrap();
        }
        let mut fixture = Fixture::new();
        fixture.flush_fault.store(11, Ordering::Relaxed);
        fixture.fields().process_bus_audio(&mut buffers(4)).unwrap();
        let emitted: Vec<_> = std::iter::from_fn(|| fixture.emitted.pop())
            .map(|event| event.bus_index)
            .collect();
        assert_eq!(emitted, [0, 2]);
    }

    #[test]
    fn exact_event_output_retires_failed_batches_and_never_reaches_the_polling_queue() {
        use crate::error::NativeOutputError;
        let mut fixture = Fixture::new();
        let process = |fixture: &mut Fixture, frames| {
            let mut output = Vec::with_capacity(1);
            let result = fixture.fields().process_tempo_buffers(
                &mut buffers(frames),
                None,
                &[],
                Some(&mut |event| {
                    if output.len() == output.capacity() {
                        return false;
                    }
                    output.push(event);
                    true
                }),
            );
            (result, output)
        };
        fixture.flush_fault.store(1, Ordering::Relaxed);
        let (result, provisional) = process(&mut fixture, 9);
        assert_eq!(provisional.len(), 1);
        assert!(matches!(
            result,
            Err(Error::NativeOutput(NativeOutputError::EventCapacity))
        ));
        assert_eq!(fixture.observed.lock().unwrap().frames, [4, 4]);
        fixture.flush_fault.store(12, Ordering::Relaxed);
        let (result, rejected) = process(&mut fixture, 4);
        assert!(matches!(
            result,
            Err(Error::NativeOutput(NativeOutputError::EventRejected))
        ));
        assert!(rejected.is_empty());

        fixture.flush_fault.store(1, Ordering::Relaxed);
        let (result, output) = process(&mut fixture, 4);
        result.unwrap();
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].sample_offset, 0);
        assert!(fixture.emitted.is_empty());
    }

    #[test]
    fn meter_anchor_preserves_native_note_ppq_and_automation_at_the_split() {
        use crate::audio::ProcessTimelineContext;
        use ProcessContext_::StatesAndFlags_ as S;

        let tempo = ProcessMusicalReference::new(0, 1, 1, 48_000).unwrap();
        let initial = tempo.with_time_signature(4, 4).unwrap();
        let changed = tempo.with_meter_anchor(7, 8, (9, 2)).unwrap();
        let changes = [ProcessTempoChange {
            sample_offset: 2,
            reference: changed,
        }];
        let mut fixture = Fixture::new();
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: 3,
                    sample_rate: 48_000,
                },
                initial,
            )
            .unwrap();

        for (offset, value) in [(1, 0.25), (2, 0.5), (5, 0.75)] {
            fixture
                .fields()
                .queue_parameter_at(7, value, offset)
                .unwrap();
        }
        let mut pcm = buffers(6);
        let notes = [on(1, 10), off(2, 10), on(5, 11)];
        std::thread::scope(|scope| {
            let mut role = fixture.fields();
            let pcm = &mut pcm;
            scope
                .spawn(move || {
                    role.process_bus_audio_with_tempo_changes(pcm, Some(&notes), &changes, None)
                })
                .join()
                .unwrap()
                .unwrap();
        });

        let observed = fixture.observed.lock().unwrap();
        assert_eq!(observed.frames, [2, 4]);
        let valid =
            (S::kProjectTimeMusicValid | S::kTempoValid | S::kBarPositionValid | S::kTimeSigValid)
                as u32;
        assert_eq!(observed.positions, [(3, 0, valid), (5, 0, valid)]);
        let bpm = initial.tempo_bpm().to_bits();
        assert_eq!(
            observed.musical,
            [
                [3.0_f64.to_bits(), bpm, 0, 4, 4],
                [5.0_f64.to_bits(), bpm, 4.5_f64.to_bits(), 7, 8]
            ]
        );
        assert_eq!(
            observed.event_ppq,
            [
                vec![4.0_f64.to_bits()],
                vec![5.0_f64.to_bits(), 8.0_f64.to_bits()]
            ]
        );
        assert_eq!(
            observed.parameters,
            [
                vec![(7, 1, 0.25_f64.to_bits())],
                vec![(7, 0, 0.5_f64.to_bits()), (7, 3, 0.75_f64.to_bits())],
            ],
        );
    }

    #[test]
    fn tempo_changes_partition_native_context_note_ppq_and_parameter_offsets() {
        use crate::audio::ProcessTimelineContext;
        use ProcessContext_::StatesAndFlags_ as S;

        let reference = |zero, denominator, duration, divisor| {
            ProcessMusicalReference::new(zero, denominator, duration, divisor)
                .unwrap()
                .with_time_signature(7, 8)
                .unwrap()
        };
        let initial = reference(67, 288_000, 1, 2);
        let changes = [
            // Author changes at samples 6.5 and 6.75 have both taken effect at 7.
            ProcessTempoChange {
                sample_offset: 2,
                reference: reference(9, 48_000, 1, 4),
            },
            ProcessTempoChange {
                sample_offset: 7,
                reference: reference(3, 48_000, 3, 4),
            },
        ];
        let mut fixture = Fixture::new();
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: 5,
                    sample_rate: 48_000,
                },
                initial,
            )
            .unwrap();
        fixture.fields().set_process_playing(true).unwrap();
        fixture.flush_fault.store(1, Ordering::Relaxed);
        for (offset, value) in [(1, 0.25), (2, 0.5), (7, 0.75)] {
            fixture
                .fields()
                .queue_parameter_at(7, value, offset)
                .unwrap();
        }
        let notes = [on(1, 10), off(2, 10), on(2, 11), off(7, 11)];
        let mut pcm = buffers(10);
        std::thread::scope(|scope| {
            let mut role = fixture.fields();
            let pcm = &mut pcm;
            scope
                .spawn(move || {
                    role.process_bus_audio_with_tempo_changes(pcm, Some(&notes), &changes, None)
                })
                .join()
                .unwrap()
                .unwrap();
        });

        let valid = (S::kProjectTimeMusicValid
            | S::kTempoValid
            | S::kBarPositionValid
            | S::kTimeSigValid
            | S::kPlaying) as u32;
        let observed = fixture.observed.lock().unwrap();
        assert_eq!(observed.frames, [2, 4, 1, 3]);
        assert_eq!(
            observed.positions,
            [(5, 0, valid), (7, 0, valid), (11, 0, valid), (12, 0, valid)]
        );
        let expected = [
            (-37.0 / 144_000.0, 120.0_f64, -3.5_f64),
            (-1.0 / 6_000.0, 240.0, -3.5),
            (1.0 / 6_000.0, 240.0, 0.0),
            (1.0 / 4_000.0, 80.0, 0.0),
        ];
        for (row, (beat, tempo, bar)) in observed.musical.iter().zip(expected) {
            assert_eq!(
                *row,
                [f64::to_bits(beat), tempo.to_bits(), bar.to_bits(), 7, 8]
            );
        }
        let notes: Vec<Vec<_>> = observed
            .received
            .iter()
            .map(|batch| batch.iter().map(|row| (row.0, row.2)).collect())
            .collect();
        assert_eq!(
            notes,
            [vec![(1, 10)], vec![(0, 10), (0, 11)], vec![], vec![(0, 11)]]
        );
        assert_eq!(
            observed.event_ppq,
            [
                vec![(-31.0_f64 / 144_000.0).to_bits()],
                vec![(-1.0_f64 / 6_000.0).to_bits(); 2],
                vec![],
                vec![(1.0_f64 / 4_000.0).to_bits()],
            ]
        );
        assert_eq!(
            observed.parameters,
            [
                vec![(7, 1, 0.25_f64.to_bits())],
                vec![(7, 0, 0.5_f64.to_bits())],
                vec![],
                vec![(7, 0, 0.75_f64.to_bits())],
            ]
        );
        drop(observed);
        assert_eq!(
            pcm.outputs[0].channels[0],
            [0.25, 0.25, 0.5, 0.5, 0.5, 0.5, 0.75, 1.0, 1.0, 1.0]
        );
        let offsets: Vec<_> = std::iter::from_fn(|| fixture.emitted.pop())
            .map(|event| event.sample_offset)
            .collect();
        assert_eq!(offsets, [0, 2, 6, 7]);
        let data = fixture.data.as_ref().unwrap();
        assert_eq!(data.musical_reference, Some(changes[1].reference));
        assert_eq!(data.process_context.projectTimeSamples, 15);
        assert_eq!(
            data.process_context.projectTimeMusic.to_bits(),
            (1.0_f64 / 3_000.0).to_bits()
        );
    }

    #[test]
    fn invalid_tempo_window_refuses_before_consuming_pcm_events_or_parameters() {
        use crate::audio::ProcessTimelineContext;

        let mut fixture = Fixture::new();
        let reference = ProcessMusicalReference::new(0, 1, 1, 2).unwrap();
        let change = |sample_offset| ProcessTempoChange {
            sample_offset,
            reference,
        };
        let notes = [on(1, 8)];
        let mut pcm = buffers(4);
        pcm.outputs[0].channels[0].fill(42.0);
        fixture.fields().queue_parameter_at(7, 0.5, 1).unwrap();
        assert!(matches!(
            fixture.fields().process_bus_audio_with_tempo_changes(
                &mut pcm,
                Some(&notes),
                &[change(1)],
                None,
            ),
            Err(Error::MusicalTime(
                MusicalTimeError::MissingInitialReference
            ))
        ));
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: -3,
                    sample_rate: 48_000,
                },
                reference,
            )
            .unwrap();
        for (offsets, index) in [
            (vec![0], 0),
            (vec![1, 1], 1),
            (vec![2, 1], 1),
            (vec![1, 4], 1),
        ] {
            let changes: Vec<_> = offsets.into_iter().map(change).collect();
            assert!(matches!(
                fixture.fields().process_bus_audio_with_tempo_changes(&mut pcm, Some(&notes), &changes, None),
                Err(Error::MusicalTime(MusicalTimeError::InvalidChangeOffset { index: actual })) if actual == index
            ));
        }
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
        assert_eq!(
            fixture
                .data
                .as_ref()
                .unwrap()
                .process_context
                .projectTimeSamples,
            -3
        );
        assert_eq!(pcm.outputs[0].channels[0], [42.0; 4]);
        assert!(fixture.chunks.is_empty());
        assert_eq!(fixture.parameters.len(), 1);
        fixture
            .fields()
            .process_bus_audio_with_tempo_changes(&mut pcm, Some(&notes), &[change(1)], None)
            .unwrap();
        let observed = fixture.observed.lock().unwrap();
        assert_eq!(observed.frames, [1, 3]);
        assert_eq!(observed.received[1][0].0, 0);
        assert_eq!(observed.parameters[1], [(7, 0, 0.5_f64.to_bits())]);
    }

    #[test]
    fn anchored_meter_reaches_borrowed_com_context_and_advances_across_bar_boundary() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        use ProcessContext_::StatesAndFlags_ as S;
        for path in [WindowPath::Flat, WindowPath::Buses, WindowPath::ScopedNotes] {
            let mut fixture = Fixture::new();
            let reference = ProcessMusicalReference::new(0, 1, 1, 2)
                .unwrap()
                .with_time_signature(7, 8)
                .unwrap();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: 83_998,
                        sample_rate: 48_000,
                    },
                    reference,
                )
                .unwrap();
            let pointer = &fixture.data.as_ref().unwrap().process_context as *const _;
            {
                let ctx = &fixture.data.as_ref().unwrap().process_context;
                assert_eq!((ctx.timeSigNumerator, ctx.timeSigDenominator), (7, 8));
                assert_eq!(ctx.barPositionMusic.to_bits(), 0);
                assert_eq!(
                    ctx.state & ((S::kBarPositionValid | S::kTimeSigValid) as u32),
                    (S::kBarPositionValid | S::kTimeSigValid) as u32
                );
            }
            // The existing in-process IAudioProcessor fixture consumes actual
            // ProcessData; this is not a third-party/native DLL qualification.
            let result = if matches!(path, WindowPath::ScopedNotes) {
                fixture.run(&mut buffers(9), &[])
            } else {
                run_sample_window(&mut fixture, path, 9).0
            };
            result.unwrap();
            {
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(observed.frames, [4, 4, 1]);
                for (row, start) in observed.musical.iter().zip([0.0_f64, 3.5, 3.5]) {
                    assert_eq!(&row[2..], &[start.to_bits(), 7, 8]);
                }
            }
            let data = fixture.data.as_ref().unwrap();
            assert_eq!(&data.process_context as *const _, pointer);
            assert_eq!(data.process_context.projectTimeSamples, 84_007);
            assert_eq!(
                data.process_context.barPositionMusic.to_bits(),
                3.5_f64.to_bits()
            );
            fixture
                .fields()
                .set_process_timeline_context(ProcessTimelineContext {
                    sample_position: 0,
                    sample_rate: 48_000,
                })
                .unwrap();
            let ctx = &fixture.data.as_ref().unwrap().process_context;
            assert_eq!(
                ctx.state & ((S::kBarPositionValid | S::kTimeSigValid) as u32),
                0
            );
            assert_eq!((ctx.timeSigNumerator, ctx.timeSigDenominator), (0, 0));
            assert_eq!(ctx.barPositionMusic.to_bits(), 0);
        }
    }

    #[test]
    fn anchored_musical_install_is_atomic_and_successful_position_only_install_clears_it() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        let mut fixture = Fixture::new();
        let reference = ProcessMusicalReference::new(-1, 7, 3, 4).unwrap();
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: -17,
                    sample_rate: 48_000,
                },
                reference,
            )
            .unwrap();
        let snapshot = context_facts(&fixture.data.as_ref().unwrap().process_context);
        let pointer = fixture.data.as_ref().unwrap().process_data.processContext;
        for rate in [0, 44_100] {
            assert!(matches!(
                fixture.fields().set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: 91,
                        sample_rate: rate
                    },
                    reference
                ),
                Err(Error::MusicalTime(MusicalTimeError::SampleRate))
            ));
            assert!(matches!(
                fixture
                    .fields()
                    .set_process_timeline_context(ProcessTimelineContext {
                        sample_position: 91,
                        sample_rate: rate
                    }),
                Err(Error::InvalidParameter(_))
            ));
            let data = fixture.data.as_ref().unwrap();
            assert_eq!(context_facts(&data.process_context), snapshot);
            assert_eq!(data.musical_reference, Some(reference));
            assert_eq!(data.process_data.processContext, pointer);
        }
        fixture
            .fields()
            .set_process_timeline_context(ProcessTimelineContext {
                sample_position: -5,
                sample_rate: 48_000,
            })
            .unwrap();
        let data = fixture.data.as_ref().unwrap();
        assert_eq!(data.musical_reference, None);
        assert_eq!(data.process_context.projectTimeSamples, -5);
        assert_eq!(data.process_context.state, 0);
        assert_eq!(data.process_context.projectTimeMusic, 0.0);
        assert_eq!(data.process_context.tempo, 0.0);
        assert_eq!(data.process_data.processContext, pointer);
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
    }

    #[test]
    fn anchored_musical_window_refusals_preserve_real_com_input_pcm_and_parameter_owners() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for bad_rate in [false, true] {
            let mut fixture = Fixture::new();
            let start = if bad_rate { -17 } else { i64::MAX - 4 };
            let reference = ProcessMusicalReference::new(start, 48_000, 3, 4).unwrap();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: start,
                        sample_rate: 48_000,
                    },
                    reference,
                )
                .unwrap();
            if bad_rate {
                fixture.data.as_mut().unwrap().process_context.sampleRate = 44_100.0;
            }
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.5,
                sample_offset: 8,
            });
            fixture.input.events.lock().unwrap().push(on(0, 71));
            fixture.chunks.push(Some(off(0, 71)));
            fixture.gui.lock().unwrap().push((17, 0.25));
            let input = fixture.input.events.lock().unwrap().clone();
            let chunks = fixture.chunks.clone();
            let parameter_owner = (fixture.parameters.as_ptr(), fixture.parameters.capacity());
            let snapshot = context_facts(&fixture.data.as_ref().unwrap().process_context);
            let (result, pcm) = run_sample_window(&mut fixture, WindowPath::Buses, 9);
            if bad_rate {
                assert!(matches!(
                    result,
                    Err(Error::MusicalTime(MusicalTimeError::SampleRate))
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::NativeEvent(NativeEventError::InvalidFrames))
                ));
            }
            assert_eq!(pcm, [93.0; 9]);
            assert_eq!(fixture.observed.lock().unwrap().calls, 0);
            assert_eq!(*fixture.input.events.lock().unwrap(), input);
            assert_eq!(fixture.chunks, chunks);
            assert_eq!(
                (fixture.parameters.as_ptr(), fixture.parameters.capacity()),
                parameter_owner
            );
            assert_eq!(fixture.parameters.len(), 1);
            assert_eq!(
                (
                    fixture.parameters[0].id,
                    fixture.parameters[0].value,
                    fixture.parameters[0].sample_offset
                ),
                (7, 0.5, 8)
            );
            assert_eq!(*fixture.gui.lock().unwrap(), [(17, 0.25)]);
            let data = fixture.data.as_ref().unwrap();
            assert_eq!(context_facts(&data.process_context), snapshot);
            assert_eq!(data.musical_reference, Some(reference));
        }
    }

    #[test]
    fn anchored_musical_post_native_fault_keeps_primary_failure_and_does_not_replay() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for native_failure in [false, true] {
            let mut fixture = Fixture::new();
            let reference = ProcessMusicalReference::new(-1, 7, 3, 4).unwrap();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    reference,
                )
                .unwrap();
            fixture.context_fault.store(3, Ordering::Relaxed);
            if native_failure {
                fixture.fail_call.store(1, Ordering::Relaxed);
            }
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.5,
                sample_offset: 8,
            });
            let mut pcm = buffers(9);
            pcm.outputs[0].channels[0].fill(93.0);
            let result = fixture.run(&mut pcm, &[]);
            if native_failure {
                assert!(matches!(result, Err(Error::ProcessFailed(code)) if code==kResultFalse));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::MusicalTime(MusicalTimeError::SampleRate))
                ));
            }
            assert_eq!(fixture.observed.lock().unwrap().frames, [4]);
            assert_eq!(pcm.outputs[0].channels[0], [93.0; 9]);
            assert!(fixture.input.events.lock().unwrap().is_empty());
            assert!(fixture.chunks.is_empty());
            assert!(fixture.parameters.is_empty());
            fixture.context_fault.store(0, Ordering::Relaxed);
            fixture.fail_call.store(0, Ordering::Relaxed);
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: 100,
                        sample_rate: 48_000,
                    },
                    reference,
                )
                .unwrap();
            fixture.run(&mut buffers(4), &[]).unwrap();
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(observed.frames, [4, 4]);
            assert!(observed.received[1].is_empty());
        }
    }
    #[test]
    fn anchored_musical_queued_ingress_refuses_before_native_without_consuming_owners() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for case in 0..4 {
            for checked in [false, true] {
                let mut fixture = Fixture::new();
                if case == 0 {
                    fixture.input.add_event(on(0, 77));
                }
                fixture
                    .fields()
                    .set_process_musical_timeline_context(
                        ProcessTimelineContext {
                            sample_position: -17,
                            sample_rate: 48_000,
                        },
                        ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
                    )
                    .unwrap();
                match case {
                    1 => fixture.input.add_event(on(0, 88)),
                    2 => fixture.chunks.push(Some(off(0, 99))),
                    3 => {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            let _guard = fixture.input.events.lock().unwrap();
                            panic!("owned poisoned ingress control");
                        }));
                    }
                    _ => {}
                }
                fixture.parameters.push(ParameterChange {
                    id: 7,
                    value: 0.75,
                    sample_offset: 0,
                });
                let original = fixture
                    .input
                    .events
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                let chunks = fixture.chunks.clone();
                let parameter_owner = (fixture.parameters.as_ptr(), fixture.parameters.capacity());
                let context = context_facts(&fixture.data.as_ref().unwrap().process_context);
                let mut pcm = buffers(4);
                pcm.outputs[0].channels[0].fill(93.0);
                let result = if checked {
                    fixture.run(&mut pcm, &[])
                } else {
                    fixture.fields().process_bus_audio(&mut pcm)
                };
                let expected = if case == 3 {
                    NativeEventError::StoragePoisoned
                } else {
                    NativeEventError::PendingEvents
                };
                assert!(
                    matches!(result, Err(Error::NativeEvent(error)) if error == expected),
                    "Some must refuse case={case} checked={checked} before native"
                );
                assert_eq!(fixture.observed.lock().unwrap().calls, 0);
                assert_eq!(pcm.outputs[0].channels[0], [93.0; 4]);
                assert_eq!(
                    *fixture
                        .input
                        .events
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()),
                    original
                );
                assert_eq!(fixture.chunks, chunks);
                assert_eq!(
                    (fixture.parameters.as_ptr(), fixture.parameters.capacity()),
                    parameter_owner
                );
                assert_eq!(fixture.parameters.len(), 1);
                assert_eq!(
                    (
                        fixture.parameters[0].id,
                        fixture.parameters[0].value,
                        fixture.parameters[0].sample_offset
                    ),
                    (7, 0.75, 0)
                );
                assert_eq!(
                    context_facts(&fixture.data.as_ref().unwrap().process_context),
                    context
                );
            }
        }
    }

    #[test]
    fn anchored_musical_late_legacy_ingress_is_not_delivered_or_discarded() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for checked in [false, true] {
            let mut fixture = Fixture::new();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
                )
                .unwrap();
            fixture.inject_legacy.store(true, Ordering::Relaxed);
            let mut pcm = buffers(9);
            if checked {
                fixture.run(&mut pcm, &[]).unwrap();
            } else {
                fixture.fields().process_bus_audio(&mut pcm).unwrap();
            }
            {
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(observed.frames, [4, 4, 1]);
                assert!(observed.received.iter().all(Vec::is_empty));
            }
            let pending = fixture.input.events.lock().unwrap().clone();
            assert_eq!(pending.len(), 1, "late original ingress must remain owned");
            assert!(matches!(
                pending[0].data,
                crate::midi::PluginEventData::NoteOn { note_id: 999, .. }
            ));
            assert_eq!(pending[0].ppq_position.to_bits(), 0);
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.75,
                sample_offset: 0,
            });
            let mut next = buffers(4);
            next.outputs[0].channels[0].fill(93.0);
            let result = if checked {
                fixture.run(&mut next, &[])
            } else {
                fixture.fields().process_bus_audio(&mut next)
            };
            assert!(
                matches!(
                    result,
                    Err(Error::NativeEvent(NativeEventError::PendingEvents))
                ),
                "late ingress must explicitly block the next Some call"
            );
            assert_eq!(fixture.observed.lock().unwrap().calls, 3);
            assert_eq!(next.outputs[0].channels[0], [93.0; 4]);
            assert_eq!(*fixture.input.events.lock().unwrap(), pending);
            assert_eq!(fixture.parameters.len(), 1);
            fixture
                .fields()
                .set_process_timeline_context(ProcessTimelineContext {
                    sample_position: 100,
                    sample_rate: 48_000,
                })
                .unwrap();
            fixture.fields().process_bus_audio(&mut next).unwrap();
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(observed.calls, 4);
            assert_eq!(observed.received[3].len(), 1);
            assert_eq!(
                observed.received[3][0].2, 999,
                "explicit None recovers the original queued event once"
            );
            assert!(fixture.input.events.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn anchored_musical_checked_events_validate_complete_batch_before_consumption() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        let mut fixture = Fixture::new();
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: -17,
                    sample_rate: 48_000,
                },
                ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
            )
            .unwrap();
        fixture.parameters.push(ParameterChange {
            id: 7,
            value: 0.75,
            sample_offset: 0,
        });
        let mut caller = on(0, 71);
        caller.ppq_position = -3.5;
        let mut pcm = buffers(4);
        pcm.outputs[0].channels[0].fill(93.0);
        let context = context_facts(&fixture.data.as_ref().unwrap().process_context);
        let mut invalid = on(3, 72);
        invalid.ppq_position = f64::NAN;
        assert!(matches!(
            fixture.run(&mut pcm, &[caller.clone(), invalid]),
            Err(Error::NativeEvent(NativeEventError::InvalidEvent {
                index: 1
            }))
        ));
        assert_eq!(fixture.observed.lock().unwrap().calls, 0);
        assert_eq!(pcm.outputs[0].channels[0], [93.0; 4]);
        assert_eq!(fixture.parameters.len(), 1);
        assert_eq!(fixture.parameters[0].value, 0.75);
        assert!(fixture.input.events.lock().unwrap().is_empty());
        assert!(fixture.chunks.is_empty());
        assert_eq!(
            context_facts(&fixture.data.as_ref().unwrap().process_context),
            context
        );
        // Explicit caller-supplied PPQ responsibility under None is unchanged.
        // Clearing the optional anchor is an explicit SDK caller operation.
        fixture
            .fields()
            .set_process_timeline_context(ProcessTimelineContext {
                sample_position: 100,
                sample_rate: 48_000,
            })
            .unwrap();
        fixture.run(&mut pcm, &[caller]).unwrap();
        let observed = fixture.observed.lock().unwrap();
        assert_eq!(observed.calls, 1);
        assert_eq!(observed.received[0].len(), 1);
        assert_eq!(observed.received[0][0].2, 71);
        assert!(fixture.parameters.is_empty());
    }
    #[test]
    fn anchored_musical_busy_ingress_refuses_without_waiting_or_consuming() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for checked in [false, true] {
            let mut fixture = Fixture::new();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
                )
                .unwrap();
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.75,
                sample_offset: 0,
            });
            let mut pcm = buffers(4);
            pcm.outputs[0].channels[0].fill(93.0);
            let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
            {
                let mut fields = fixture.fields();
                let original_ingress = fields.input_events;
                // The same-thread held owner would deadlock a blocking check.
                // The admitted guard must return StorageBusy without acquiring it.
                let _held = original_ingress.events.lock().unwrap();
                let result = if checked {
                    fields.process_bus_audio_with_note_events(&mut pcm, &[])
                } else {
                    fields.process_bus_audio(&mut pcm)
                };
                assert!(matches!(
                    result,
                    Err(Error::NativeEvent(NativeEventError::StorageBusy))
                ));
            }
            assert_eq!(fixture.observed.lock().unwrap().calls, 0);
            assert_eq!(pcm.outputs[0].channels[0], [93.0; 4]);
            assert_eq!(fixture.parameters.len(), 1);
            assert_eq!(fixture.parameters[0].value, 0.75);
            assert_eq!(
                fixture.data.as_ref().unwrap().process_data.inputEvents,
                pointer
            );
            assert!(fixture.input.events.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn anchored_musical_empty_retained_slots_and_capacity_are_not_events() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for checked in [false, true] {
            let mut fixture = Fixture::new();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
                )
                .unwrap();
            fixture.chunks.resize_with(3, || None);
            let chunks = (fixture.chunks.as_ptr(), fixture.chunks.capacity());
            let original = {
                let mut queue = fixture.input.events.lock().unwrap();
                queue.reserve(8192);
                (queue.as_ptr(), queue.capacity())
            };
            let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
            let mut pcm = buffers(9);
            if checked {
                fixture.run(&mut pcm, &[]).unwrap();
            } else {
                fixture.fields().process_bus_audio(&mut pcm).unwrap();
            }
            assert_eq!(fixture.observed.lock().unwrap().frames, [4, 4, 1]);
            assert!(fixture
                .observed
                .lock()
                .unwrap()
                .received
                .iter()
                .all(Vec::is_empty));
            assert_eq!(fixture.chunks.len(), 3);
            assert!(fixture.chunks.iter().all(Option::is_none));
            assert_eq!((fixture.chunks.as_ptr(), fixture.chunks.capacity()), chunks);
            let queue = fixture.input.events.lock().unwrap();
            assert!(queue.is_empty());
            assert_eq!((queue.as_ptr(), queue.capacity()), original);
            assert_eq!(
                fixture.data.as_ref().unwrap().process_data.inputEvents,
                pointer
            );
        }
    }

    #[test]
    fn anchored_musical_late_ingress_and_pointer_survive_native_or_advance_failure() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for checked in [false, true] {
            for native_failure in [false, true] {
                let mut fixture = Fixture::new();
                let context = ProcessTimelineContext {
                    sample_position: -17,
                    sample_rate: 48_000,
                };
                let reference = ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap();
                fixture
                    .fields()
                    .set_process_musical_timeline_context(context, reference)
                    .unwrap();
                fixture.inject_legacy.store(true, Ordering::Relaxed);
                fixture.context_fault.store(3, Ordering::Relaxed);
                if native_failure {
                    fixture.fail_call.store(1, Ordering::Relaxed);
                }
                fixture.parameters.push(ParameterChange {
                    id: 7,
                    value: 0.75,
                    sample_offset: 8,
                });
                let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
                let mut pcm = buffers(9);
                pcm.outputs[0].channels[0].fill(93.0);
                let result = if checked {
                    fixture.run(&mut pcm, &[])
                } else {
                    fixture.fields().process_bus_audio(&mut pcm)
                };
                if native_failure {
                    assert!(
                        matches!(result, Err(Error::ProcessFailed(value)) if value == kResultFalse)
                    );
                } else {
                    assert!(matches!(
                        result,
                        Err(Error::MusicalTime(MusicalTimeError::SampleRate))
                    ));
                }
                assert_eq!(fixture.observed.lock().unwrap().frames, [4]);
                assert!(fixture.observed.lock().unwrap().received[0].is_empty());
                assert_eq!(pcm.outputs[0].channels[0], [93.0; 9]);
                assert_eq!(
                    fixture.data.as_ref().unwrap().process_data.inputEvents,
                    pointer
                );
                let pending = fixture.input.events.lock().unwrap().clone();
                assert_eq!(pending.len(), 1);
                assert!(matches!(
                    pending[0].data,
                    crate::midi::PluginEventData::NoteOn { note_id: 999, .. }
                ));
                assert!(
                    fixture.parameters.is_empty(),
                    "consumed native failure keeps original cleanup"
                );
                fixture.context_fault.store(0, Ordering::Relaxed);
                fixture.fail_call.store(0, Ordering::Relaxed);
                fixture
                    .fields()
                    .set_process_musical_timeline_context(context, reference)
                    .unwrap();
                let mut next = buffers(4);
                next.outputs[0].channels[0].fill(93.0);
                assert!(matches!(
                    fixture.fields().process_bus_audio(&mut next),
                    Err(Error::NativeEvent(NativeEventError::PendingEvents))
                ));
                assert_eq!(fixture.observed.lock().unwrap().calls, 1);
                assert_eq!(next.outputs[0].channels[0], [93.0; 4]);
                assert_eq!(*fixture.input.events.lock().unwrap(), pending);
                fixture
                    .fields()
                    .set_process_timeline_context(context)
                    .unwrap();
                fixture.fields().process_bus_audio(&mut next).unwrap();
                let observed = fixture.observed.lock().unwrap();
                assert_eq!(observed.calls, 2);
                assert_eq!(observed.received[1].len(), 1);
                assert_eq!(observed.received[1][0].2, 999);
                assert_eq!(
                    fixture.data.as_ref().unwrap().process_data.inputEvents,
                    pointer
                );
                assert!(fixture.input.events.lock().unwrap().is_empty());
            }
        }
    }
    #[test]
    fn anchored_musical_reference_occupies_the_existing_complete_process_box() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        use crate::host_storage::{HostStorageKind, HostStorageRef};
        let mut fixture = Fixture::new();
        let (address, layout) = {
            let process = fixture.data.as_ref().unwrap();
            let observed = HostStorageRef::boxed(process);
            assert_eq!(observed.kind(), HostStorageKind::CompleteAllocation);
            assert_eq!(
                observed.layout(),
                std::alloc::Layout::new::<HostProcessData>()
            );
            let field = std::ptr::from_ref(&process.musical_reference) as usize;
            assert!(field >= observed.address());
            assert!(
                field + std::mem::size_of::<Option<crate::audio::ProcessMusicalReference>>()
                    <= observed.address() + observed.layout().size()
            );
            assert_eq!(process.musical_reference, None);
            (observed.address(), observed.layout())
        };
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: -17,
                    sample_rate: 48_000,
                },
                ProcessMusicalReference::new(-18, 48_000, 3, 4).unwrap(),
            )
            .unwrap();
        let process = fixture.data.as_ref().unwrap();
        let observed = HostStorageRef::boxed(process);
        assert_eq!((observed.address(), observed.layout()), (address, layout));
        assert!(process.musical_reference.is_some());
        // This is the original visitor primitive's complete Box observation,
        // not an Audio grant or a complete native/plugin heap qualification.
    }

    #[test]
    fn anchored_checked_ppq_uses_immutable_call_start_and_preserves_late_ingress() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        let mut fixture = Fixture::new();
        fixture
            .fields()
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: -17,
                    sample_rate: 48_000,
                },
                ProcessMusicalReference::new(-19, 7, 3, 4).unwrap(),
            )
            .unwrap();
        fixture.inject_legacy.store(true, Ordering::Relaxed);
        let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
        let backing = (fixture.chunks.as_ptr(), fixture.chunks.capacity());
        let events = [on(0, 71), off(3, 71), on(4, 72), off(8, 72)];
        fixture.run(&mut buffers(9), &events).unwrap();
        assert_eq!(
            (fixture.chunks.as_ptr(), fixture.chunks.capacity()),
            backing
        );
        assert!(fixture.chunks.is_empty());
        assert_eq!(
            fixture.data.as_ref().unwrap().process_data.inputEvents,
            pointer
        );
        let observed = fixture.observed.lock().unwrap();
        assert_eq!(observed.frames, [4, 4, 1]);
        assert_eq!(
            observed.event_ppq,
            [
                vec![0x400cf2d7a85bcd6b, 0x400cf303592b5545],
                vec![0x400cf311e970828d],
                vec![0x400cf34c2a8537b0],
            ]
        );
        drop(observed);
        let pending = fixture.input.events.lock().unwrap().clone();
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            fixture.run(&mut buffers(1), &[]),
            Err(Error::NativeEvent(NativeEventError::PendingEvents))
        ));
        assert_eq!(*fixture.input.events.lock().unwrap(), pending);
    }

    #[test]
    fn anchored_checked_getter_busy_latches_failure_before_pcm_and_restores_pointer() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for native_failure in [false, true] {
            let mut fixture = Fixture::new();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: 0,
                        sample_rate: 48_000,
                    },
                    ProcessMusicalReference::new(0, 1, 1, 2).unwrap(),
                )
                .unwrap();
            fixture.active_busy.store(true, Ordering::Relaxed);
            if native_failure {
                fixture.fail_call.store(1, Ordering::Relaxed);
            }
            fixture.parameters.push(ParameterChange {
                id: 7,
                value: 0.75,
                sample_offset: 0,
            });
            let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
            let mut pcm = buffers(4);
            pcm.outputs[0].channels[0].fill(93.0);
            let result = fixture.run(&mut pcm, &[on(0, 71)]);
            if native_failure {
                assert!(matches!(
                    result,
                    Err(Error::ProcessFailed(code)) if code == kResultFalse
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::NativeEvent(NativeEventError::StorageBusy))
                ));
            }
            assert_eq!(fixture.observed.lock().unwrap().calls, 1);
            assert_eq!(pcm.outputs[0].channels[0], [93.0; 4]);
            assert_eq!(
                fixture.data.as_ref().unwrap().process_data.inputEvents,
                pointer
            );
            assert!(fixture.parameters.is_empty());
            assert!(fixture.chunks.is_empty());
            for anchored in [true, false] {
                if !anchored {
                    fixture
                        .fields()
                        .set_process_timeline_context(ProcessTimelineContext {
                            sample_position: 4,
                            sample_rate: 48_000,
                        })
                        .unwrap();
                }
                assert!(matches!(
                    fixture.run(&mut pcm, &[]),
                    Err(Error::NativeEvent(NativeEventError::StorageBusy))
                ));
                assert!(matches!(
                    fixture.fields().process_bus_audio(&mut pcm),
                    Err(Error::NativeEvent(NativeEventError::StorageBusy))
                ));
                assert_eq!(fixture.observed.lock().unwrap().calls, 1);
            }
        }
    }

    #[test]
    fn anchored_checked_cleanup_busy_blocks_some_and_none_without_replacement_storage() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        let mut fixture = Fixture::new();
        let active = fixture.data.as_ref().unwrap().active_note_events.clone();
        let backing = (fixture.chunks.as_ptr(), fixture.chunks.capacity());
        let reference = ProcessMusicalReference::new(0, 1, 1, 2).unwrap();
        active
            .begin(&mut fixture.chunks, &[on(0, 71)], |offset| {
                reference.quarter_notes_at(i64::from(offset), 48_000).ok()
            })
            .unwrap();
        assert_eq!(
            active.test_finish_while_busy(&mut fixture.chunks),
            Err(NativeEventError::StorageBusy)
        );
        assert_eq!(fixture.chunks.capacity(), 0);
        for anchored in [true, false] {
            let context = ProcessTimelineContext {
                sample_position: 0,
                sample_rate: 48_000,
            };
            if anchored {
                fixture
                    .fields()
                    .set_process_musical_timeline_context(
                        context,
                        ProcessMusicalReference::new(0, 1, 1, 2).unwrap(),
                    )
                    .unwrap();
            } else {
                fixture
                    .fields()
                    .set_process_timeline_context(context)
                    .unwrap();
            }
            let mut pcm = buffers(4);
            pcm.outputs[0].channels[0].fill(93.0);
            assert!(matches!(
                fixture.run(&mut pcm, &[]),
                Err(Error::NativeEvent(NativeEventError::StorageBusy))
            ));
            assert!(matches!(
                fixture.fields().process_bus_audio(&mut pcm),
                Err(Error::NativeEvent(NativeEventError::StorageBusy))
            ));
            assert_eq!(fixture.chunks.capacity(), 0);
            assert_eq!(pcm.outputs[0].channels[0], [93.0; 4]);
            assert_eq!(fixture.observed.lock().unwrap().calls, 0);
        }
        assert_ne!(backing.1, 0); // Original allocation remains owned by closed COM.
    }

    #[test]
    fn anchored_checked_late_ingress_survives_native_and_advance_failures() {
        use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
        for native_failure in [true, false] {
            let mut fixture = Fixture::new();
            fixture
                .fields()
                .set_process_musical_timeline_context(
                    ProcessTimelineContext {
                        sample_position: -17,
                        sample_rate: 48_000,
                    },
                    ProcessMusicalReference::new(-19, 7, 3, 4).unwrap(),
                )
                .unwrap();
            fixture.inject_legacy.store(true, Ordering::Relaxed);
            if native_failure {
                fixture.fail_call.store(1, Ordering::Relaxed);
            } else {
                fixture.context_fault.store(1, Ordering::Relaxed);
            }
            let pointer = fixture.data.as_ref().unwrap().process_data.inputEvents;
            let backing = (fixture.chunks.as_ptr(), fixture.chunks.capacity());
            let mut pcm = buffers(9);
            pcm.outputs[0].channels[0].fill(93.0);
            let result = fixture.run(&mut pcm, &[on(0, 71), off(8, 71)]);
            if native_failure {
                assert!(matches!(
                    result,
                    Err(Error::ProcessFailed(code)) if code == kResultFalse
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::NativeEvent(NativeEventError::InvalidFrames))
                ));
            }
            assert_eq!(
                fixture.data.as_ref().unwrap().process_data.inputEvents,
                pointer
            );
            assert_eq!(
                (fixture.chunks.as_ptr(), fixture.chunks.capacity()),
                backing
            );
            assert!(fixture.chunks.is_empty());
            assert_eq!(pcm.outputs[0].channels[0], [93.0; 9]);
            let pending = fixture.input.events.lock().unwrap().clone();
            assert_eq!(pending.len(), 1);
            fixture.context_fault.store(0, Ordering::Relaxed);
            fixture
                .fields()
                .set_process_timeline_context(ProcessTimelineContext {
                    sample_position: 100,
                    sample_rate: 48_000,
                })
                .unwrap();
            fixture
                .run(&mut buffers(1), &[])
                .expect_err("None checked cannot consume another producer");
            assert_eq!(*fixture.input.events.lock().unwrap(), pending);
            fixture.fields().process_bus_audio(&mut buffers(1)).unwrap();
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(observed.calls, 2);
            assert_eq!(observed.received[0].len(), 1);
            assert_eq!(observed.received[1].len(), 1);
            assert_eq!(observed.received[1][0].2, 999);
            assert!(fixture.input.events.lock().unwrap().is_empty());
        }
    }
    type PendingFlushSnapshot = ([usize; 12], [u64; 9], Vec<(u32, i32, u64)>);
    fn pending_flush_snapshot(f: &Fixture) -> PendingFlushSnapshot {
        let data = f.data.as_ref().unwrap();
        let p = &data.process_data;
        let c = &data.process_context;
        (
            [
                p.processMode as usize,
                p.symbolicSampleSize as usize,
                p.numSamples as usize,
                p.numInputs as usize,
                p.numOutputs as usize,
                p.inputs as usize,
                p.outputs as usize,
                p.inputParameterChanges as usize,
                p.outputParameterChanges as usize,
                p.inputEvents as usize,
                p.outputEvents as usize,
                p.processContext as usize,
            ],
            [
                c.state as u64,
                c.sampleRate.to_bits(),
                c.projectTimeSamples as u64,
                c.continousTimeSamples as u64,
                c.systemTime as u64,
                c.projectTimeMusic.to_bits(),
                c.tempo.to_bits(),
                c.barPositionMusic.to_bits(),
                c.cycleStartMusic.to_bits(),
            ],
            f.parameters
                .iter()
                .map(|p| (p.id, p.sample_offset, p.value.to_bits()))
                .collect(),
        )
    }

    fn initial_flush_fixture() -> Fixture {
        use crate::initial_parameter_input::{InitialParameterStorage, InitialParameterValue};
        let mut fixture = Fixture::new();
        let handler = ComWrapper::new(ComponentHandler::new(Arc::new(Mutex::new(
            Vec::with_capacity(16),
        ))));
        for (id, value) in [(7, 0.75), (3, 0.25)] {
            assert_eq!(unsafe { handler.performEdit(id, value) }, kResultOk);
        }
        let source = handler.editor_event_source_status();
        let cohort = handler.pending_restart_cohort();
        handler
            .handoff_initial_parameters(
                &fixture.data.as_ref().unwrap().input_param_changes,
                cohort,
                source,
                &[
                    InitialParameterValue {
                        id: 7,
                        normalized: 0.75,
                    },
                    InitialParameterValue {
                        id: 3,
                        normalized: 0.25,
                    },
                ],
                InitialParameterStorage::for_parameter_count(2).unwrap(),
            )
            .unwrap();
        assert!(handler.editor_event_source_status().closed_empty());
        assert!(fixture.parameters.is_empty());
        assert!(fixture
            .data
            .as_ref()
            .unwrap()
            .input_param_changes
            .has_active_points()
            .unwrap());
        fixture.handler = Some(handler);
        fixture
    }

    #[test]
    fn pending_parameter_flush_consumes_only_certified_initial_com_once() {
        use crate::plugin::PendingParameterFlushOutcome as Outcome;
        for failed in [false, true] {
            let mut fixture = initial_flush_fixture();
            let input = fixture.data.as_ref().unwrap().input_param_changes.clone();
            let retained = input.queues.lock().unwrap()[0]
                .to_com_ptr::<IParamValueQueue>()
                .unwrap();
            assert_eq!(unsafe { input.getParameterCount() }, 2);
            assert_eq!(unsafe { input.getParameterData(0) }, retained.as_ptr());
            // Actual COM reads preserve the initial projection's provenance.
            assert_eq!(unsafe { retained.getParameterId() }, 7);
            assert_eq!(unsafe { retained.getPointCount() }, 1);
            let mut offset = -1;
            let mut value = 0.0;
            assert_eq!(
                unsafe { retained.getPoint(0, &mut offset, &mut value) },
                kResultOk
            );
            assert_eq!((offset, value), (0, 0.75));
            let before = pending_flush_snapshot(&fixture);
            let source = fixture
                .handler
                .as_ref()
                .unwrap()
                .editor_event_source_status();
            let cohort = fixture.handler.as_ref().unwrap().pending_restart_cohort();
            if failed {
                fixture.fail_call.store(1, Ordering::Relaxed);
            }
            let result = fixture.fields().flush_pending_parameter_changes();
            if failed {
                assert!(matches!(result, Err(Error::ProcessFailed(code)) if code == kResultFalse));
            } else {
                assert_eq!(result.unwrap(), Outcome::Flushed);
            }
            assert_eq!(pending_flush_snapshot(&fixture), before);
            assert_eq!(
                fixture
                    .handler
                    .as_ref()
                    .unwrap()
                    .editor_event_source_status(),
                source
            );
            assert_eq!(
                fixture.handler.as_ref().unwrap().pending_restart_cohort(),
                cohort
            );
            assert!(!input.has_active_points().unwrap());
            assert_eq!(
                fixture.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::NoPending
            );
            let observed = fixture.observed.lock().unwrap();
            assert_eq!(observed.calls, 1);
            assert_eq!(observed.frames, [0]);
            assert_eq!(
                observed.parameters,
                [vec![(7, 0, 0.75_f64.to_bits()), (3, 0, 0.25_f64.to_bits())]]
            );
            assert_eq!(observed.native_io, [(0, 0, true, true, true)]);
            drop(observed);
            // The retained queue remains a real COM object after consumption.
            assert_eq!(unsafe { retained.getPointCount() }, 1);
            input.enqueue(7, 0, 0.5);
            assert_eq!(
                fixture.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::Refused(crate::plugin::PendingParameterFlushRefusal::ExistingInput)
            );
            assert_eq!(fixture.observed.lock().unwrap().calls, 1);
        }
    }

    #[test]
    fn pending_parameter_flush_initial_provenance_rejects_every_new_producer() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        for case in [
            "add_point",
            "add_data",
            "enqueue",
            "reactivate",
            "mixed",
            "empty",
            "offset_one",
            "offset_negative",
            "nan",
            "duplicate",
            "feedback",
            "point_busy",
        ] {
            let mut fixture = initial_flush_fixture();
            let input = fixture.data.as_ref().unwrap().input_param_changes.clone();
            assert!(input
                .initial_pending_flush_input(fixture.handler.as_deref())
                .unwrap());
            let retained = input.queues.lock().unwrap()[0]
                .to_com_ptr::<IParamValueQueue>()
                .unwrap();
            let mut expected = Refusal::ExistingInput;
            match case {
                "add_point" => {
                    assert_eq!(unsafe { retained.addPoint(0, 0.875, &mut 0) }, kResultOk);
                }
                "add_data" => {
                    assert!(!unsafe { input.addParameterData(&7, &mut 0) }.is_null());
                }
                "enqueue" => input.enqueue(7, 0, 0.875),
                "reactivate" => {
                    input.clear_all();
                    input.enqueue(7, 0, 0.75);
                }
                "mixed" => fixture.parameters.push(ParameterChange {
                    id: 9,
                    sample_offset: 0,
                    value: 0.5,
                }),
                "empty" => input.queues.lock().unwrap()[0]
                    .points
                    .lock()
                    .unwrap()
                    .clear(),
                "offset_one" => input.queues.lock().unwrap()[0].points.lock().unwrap()[0].0 = 1,
                "offset_negative" => {
                    input.queues.lock().unwrap()[0].points.lock().unwrap()[0].0 = -1
                }
                "nan" => input.queues.lock().unwrap()[0].points.lock().unwrap()[0].1 = f64::NAN,
                "duplicate" => input.queues.lock().unwrap()[1]
                    .param_id
                    .store(7, Ordering::Relaxed),
                "feedback" => {
                    assert_eq!(
                        unsafe { fixture.handler.as_ref().unwrap().performEdit(7, 0.5) },
                        kResultOk
                    );
                    expected = Refusal::SourceValuesPending;
                }
                "point_busy" => expected = Refusal::StorageBusy,
                _ => unreachable!(),
            }
            let queue = input.queues.lock().unwrap()[0].clone();
            let guard = (case == "point_busy").then(|| queue.points.lock().unwrap());
            let source = fixture
                .handler
                .as_ref()
                .unwrap()
                .editor_event_source_status();
            let cohort = fixture.handler.as_ref().unwrap().pending_restart_cohort();
            let before = pending_flush_snapshot(&fixture);
            assert_eq!(
                fixture.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::Refused(expected),
                "{case}"
            );
            assert_eq!(pending_flush_snapshot(&fixture), before, "{case}");
            assert_eq!(
                fixture
                    .handler
                    .as_ref()
                    .unwrap()
                    .editor_event_source_status(),
                source,
                "{case}"
            );
            assert_eq!(
                fixture.handler.as_ref().unwrap().pending_restart_cohort(),
                cohort,
                "{case}"
            );
            assert_eq!(fixture.observed.lock().unwrap().calls, 0, "{case}");
            drop(guard);
        }
    }

    #[test]
    fn generic_processing_consumes_initial_com_without_reactivating_its_origin() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        let mut fixture = initial_flush_fixture();
        let input = fixture.data.as_ref().unwrap().input_param_changes.clone();
        fixture.fields().process_bus_audio(&mut buffers(4)).unwrap();
        assert!(!input.has_active_points().unwrap());
        assert_eq!(
            fixture.fields().flush_pending_parameter_changes().unwrap(),
            Outcome::NoPending
        );
        assert_eq!(fixture.observed.lock().unwrap().calls, 1);
        let mut index = -1;
        let queue = unsafe { input.addParameterData(&7, &mut index) };
        let queue = unsafe { ComRef::from_raw(queue) }.unwrap();
        assert_eq!(unsafe { queue.addPoint(0, 0.75, &mut index) }, kResultOk);
        assert_eq!(
            fixture.fields().flush_pending_parameter_changes().unwrap(),
            Outcome::Refused(Refusal::ExistingInput)
        );
        assert_eq!(fixture.observed.lock().unwrap().calls, 1);
    }

    #[test]
    fn pending_parameter_flush_preserves_context_and_retained_com_queues() {
        use crate::plugin::PendingParameterFlushOutcome as Outcome;
        for recycled in [false, true] {
            let mut f = Fixture::new();
            assert_eq!(
                f.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::NoPending
            );
            assert_eq!(f.observed.lock().unwrap().calls, 0);
            let data = f.data.as_mut().unwrap();
            data.process_context.projectTimeSamples = -73;
            data.process_context.continousTimeSamples = 81;
            data.process_context.systemTime = 92;
            data.process_context.projectTimeMusic = -1.25;
            data.process_context.tempo = 80.0;
            let retained = if recycled {
                data.input_param_changes.enqueue(99, 2, 0.125);
                let queues = data.input_param_changes.queues.lock().unwrap();
                let retained = queues[0].to_com_ptr::<IParamValueQueue>().unwrap();
                data.input_param_changes.clear_all();
                Some(retained)
            } else {
                None
            };
            f.parameters.extend([
                ParameterChange {
                    id: 9,
                    sample_offset: 0,
                    value: 0.5,
                },
                ParameterChange {
                    id: 3,
                    sample_offset: 0,
                    value: 0.75,
                },
                ParameterChange {
                    id: 9,
                    sample_offset: 0,
                    value: 0.25,
                },
            ]);
            let before = pending_flush_snapshot(&f);
            f.context_fault.store(3, Ordering::Relaxed);
            f.flush_fault.store(4, Ordering::Relaxed);
            assert_eq!(
                f.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::Flushed
            );
            let after = pending_flush_snapshot(&f);
            assert_eq!((after.0, after.1), (before.0, before.1));
            assert!(f.parameters.is_empty());
            assert!(!f
                .data
                .as_ref()
                .unwrap()
                .input_param_changes
                .has_active_points()
                .unwrap());
            let observed = f.observed.lock().unwrap();
            assert_eq!(observed.frames, [0]);
            assert_eq!(observed.native_io, [(0, 0, true, true, true)]);
            assert_eq!(
                observed.parameters,
                [vec![(9, 0, 0.25_f64.to_bits()), (3, 0, 0.75_f64.to_bits())]]
            );
            drop(observed);
            if let Some(retained) = retained {
                let (mut offset, mut value) = (0, 0.0);
                assert_eq!(unsafe { retained.getParameterId() }, 99);
                assert_eq!(unsafe { retained.getPointCount() }, 1);
                assert_eq!(
                    unsafe { retained.getPoint(0, &mut offset, &mut value) },
                    kResultOk
                );
                assert_eq!((offset, value), (2, 0.125));
                drop(retained); // Genuine AddRef kept the displaced old queue alive.
            }
            assert_eq!(
                f.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::NoPending
            );
            assert_eq!(f.observed.lock().unwrap().calls, 1);
        }
    }

    #[test]
    fn pending_parameter_flush_rejects_bad_whole_batches_and_foreign_input_before_native() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        for case in [
            "nan",
            "infinite",
            "range",
            "late",
            "negative",
            "capacity",
            "legacy",
            "chunk",
            "active_com",
            "empty_used_com",
            "not_processing",
            "context",
        ] {
            let mut f = Fixture::new();
            f.data
                .as_ref()
                .unwrap()
                .input_param_changes
                .enqueue(99, 2, 0.125);
            f.data.as_ref().unwrap().input_param_changes.clear_all();
            f.parameters.push(ParameterChange {
                id: 7,
                sample_offset: 0,
                value: 0.5,
            });
            let mut expected = Refusal::InvalidBatch;
            match case {
                "nan" | "infinite" | "range" | "late" | "negative" => {
                    f.parameters.push(ParameterChange {
                        id: 8,
                        value: match case {
                            "nan" => f64::NAN,
                            "infinite" => f64::INFINITY,
                            "range" => 1.25,
                            _ => 0.75,
                        },
                        sample_offset: match case {
                            "late" => 1,
                            "negative" => -1,
                            _ => 0,
                        },
                    })
                }
                "capacity" => f.parameters.resize(
                    MAX_PENDING_PARAM_CHANGES + 1,
                    ParameterChange {
                        id: 7,
                        sample_offset: 0,
                        value: 0.5,
                    },
                ),
                "legacy" => {
                    f.input.add_event(on(0, 20));
                    expected = Refusal::PendingEvents;
                }
                "chunk" => {
                    f.chunks.push(Some(on(0, 20)));
                    expected = Refusal::PendingEvents;
                }
                "active_com" | "empty_used_com" => {
                    f.data
                        .as_ref()
                        .unwrap()
                        .input_param_changes
                        .enqueue(8, 0, 0.75);
                    if case == "empty_used_com" {
                        f.parameters.clear();
                        f.data
                            .as_ref()
                            .unwrap()
                            .input_param_changes
                            .queues
                            .lock()
                            .unwrap()[0]
                            .points
                            .lock()
                            .unwrap()
                            .clear();
                    }
                    expected = Refusal::ExistingInput;
                }
                "not_processing" => expected = Refusal::NotProcessing,
                "context" => {
                    f.data.as_mut().unwrap().process_context.sampleRate = 44_100.0;
                    expected = Refusal::InvalidContext;
                }
                _ => unreachable!(),
            }
            let before = pending_flush_snapshot(&f);
            let input = f.data.as_ref().unwrap().input_param_changes.clone();
            let queues = input
                .queues
                .lock()
                .unwrap()
                .iter()
                .map(|q| {
                    (
                        q.as_com_ref::<IParamValueQueue>().unwrap().as_ptr() as usize,
                        q.param_id(),
                        q.points
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|(o, v)| (*o, v.to_bits()))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            let mut fields = f.fields();
            if case == "not_processing" {
                fields.is_processing = false;
            }
            assert_eq!(
                fields.flush_pending_parameter_changes().unwrap(),
                Outcome::Refused(expected),
                "case={case}"
            );
            assert_eq!(pending_flush_snapshot(&f), before, "case={case}");
            let after = input
                .queues
                .lock()
                .unwrap()
                .iter()
                .map(|q| {
                    (
                        q.as_com_ref::<IParamValueQueue>().unwrap().as_ptr() as usize,
                        q.param_id(),
                        q.points
                            .lock()
                            .unwrap()
                            .iter()
                            .map(|(o, v)| (*o, v.to_bits()))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(after, queues, "case={case}");
            assert_eq!(f.observed.lock().unwrap().calls, 0);
        }
    }

    #[test]
    fn pending_parameter_flush_busy_poison_and_mixed_source_do_not_publish() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        for case in [
            "busy",
            "poison",
            "source_value",
            "feedback",
            "source_failure",
            "output_busy",
        ] {
            let mut f = Fixture::new();
            f.parameters.push(ParameterChange {
                id: 7,
                sample_offset: 0,
                value: 0.5,
            });
            let handler = ComWrapper::new(ComponentHandler::new(Arc::new(Mutex::new(Vec::new()))));
            f.handler = Some(handler.clone());
            let input = f.data.as_ref().unwrap().input_param_changes.clone();
            let output = f
                .data
                .as_ref()
                .unwrap()
                .output_param_changes
                .legacy()
                .clone();
            let expected = match case {
                "busy" | "output_busy" => Refusal::StorageBusy,
                "poison" => Refusal::StoragePoisoned,
                "source_value" => {
                    assert_eq!(unsafe { handler.performEdit(0, 0.75) }, kResultOk);
                    Refusal::SourceValuesPending
                }
                "feedback" => {
                    assert_eq!(unsafe { handler.performEdit(0, 0.75) }, kResultOk);
                    assert!(matches!(
                        handler.take_editor_events(),
                        crate::plugin::NativeEditorEventDrain::Complete { .. }
                    ));
                    Refusal::DspFeedbackPending
                }
                "source_failure" => {
                    assert_eq!(unsafe { handler.endEdit(0) }, kResultFalse);
                    Refusal::InvalidSource
                }
                _ => unreachable!(),
            };
            if matches!(case, "busy" | "poison" | "source_failure" | "output_busy") {
                f.parameters.clear();
            }
            if case == "poison" {
                assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _guard = input.queues.lock().unwrap();
                    panic!("controlled input poison");
                }))
                .is_err());
            }
            let before = pending_flush_snapshot(&f);
            let source = handler.editor_event_source_status();
            let cohort = handler.pending_restart_cohort();
            let feedback = handler.parameter_changes.lock().unwrap().clone();
            let guard = if case == "busy" {
                Some(input.queues.lock().unwrap())
            } else if case == "output_busy" {
                Some(output.queues.lock().unwrap())
            } else {
                None
            };
            assert_eq!(
                f.fields().flush_pending_parameter_changes().unwrap(),
                Outcome::Refused(expected),
                "case={case}"
            );
            drop(guard);
            assert_eq!(pending_flush_snapshot(&f), before);
            assert_eq!(handler.editor_event_source_status(), source);
            assert_eq!(handler.pending_restart_cohort(), cohort);
            assert_eq!(*handler.parameter_changes.lock().unwrap(), feedback);
            assert_eq!(f.observed.lock().unwrap().calls, 0);
        }
    }

    #[test]
    fn pending_parameter_flush_collects_fresh_output_across_normal_successive_calls() {
        use crate::plugin::PendingParameterFlushOutcome as Outcome;
        let mut f = Fixture::new();
        f.flush_fault.store(1, Ordering::Relaxed);
        f.parameters.push(ParameterChange {
            id: 7,
            sample_offset: 0,
            value: 0.5,
        });
        assert_eq!(
            f.fields().flush_pending_parameter_changes().unwrap(),
            Outcome::Flushed
        );
        assert_eq!(f.feedback.pop(), Some((77, 0.25)));
        assert!(f.feedback.is_empty());
        assert!(f.emitted.pop().is_some());
        assert!(f.emitted.is_empty());
        let mut pcm = buffers(4);
        f.fields().process_bus_audio(&mut pcm).unwrap();
        assert_eq!(pcm.outputs[0].channels[0], [0.5; 4]);
        assert_eq!(f.feedback.pop(), Some((77, 0.5)));
        assert!(f.feedback.is_empty());
        assert!(f.emitted.pop().is_some());
        assert!(f.emitted.is_empty());
        f.fields().process_bus_audio(&mut pcm).unwrap();
        assert_eq!(pcm.outputs[0].channels[0], [0.75; 4]);
        assert_eq!(f.feedback.pop(), Some((77, 0.75)));
        assert!(f.feedback.is_empty());
        assert!(f.emitted.pop().is_some());
        assert!(f.emitted.is_empty());
        let observations = f.observed.lock().unwrap();
        assert_eq!(observations.frames, [0, 4, 4]);
        assert!(observations.parameters[1].is_empty() && observations.parameters[2].is_empty());
    }

    #[test]
    fn pending_parameter_flush_post_failure_preserves_output_and_never_replays_input() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        for (fault, native_failure) in [(0, true), (2, false), (3, false), (2, true)] {
            let mut f = Fixture::new();
            f.parameters.push(ParameterChange {
                id: 7,
                sample_offset: 0,
                value: 0.5,
            });
            f.flush_fault.store(fault, Ordering::Relaxed);
            if native_failure {
                f.fail_call.store(1, Ordering::Relaxed);
            }
            let before = pending_flush_snapshot(&f);
            let result = f.fields().flush_pending_parameter_changes();
            if native_failure {
                assert!(matches!(result, Err(Error::ProcessFailed(1))));
            } else {
                assert!(matches!(
                    result,
                    Err(Error::NativeOutput(
                        crate::error::NativeOutputError::StoragePoisoned
                    ))
                ));
            }
            assert!(f.parameters.is_empty());
            assert!(!f
                .data
                .as_ref()
                .unwrap()
                .input_param_changes
                .has_active_points()
                .unwrap());
            let after = pending_flush_snapshot(&f);
            assert_eq!((after.0, after.1), (before.0, before.1));
            assert_eq!(f.observed.lock().unwrap().calls, 1);
            if fault == 0 {
                assert_eq!(
                    f.fields().flush_pending_parameter_changes().unwrap(),
                    Outcome::NoPending
                );
                f.fail_call.store(0, Ordering::Relaxed);
                f.fields().process_bus_audio(&mut buffers(4)).unwrap();
                assert!(f.observed.lock().unwrap().parameters[1].is_empty());
            } else {
                assert_eq!(
                    f.fields().flush_pending_parameter_changes().unwrap(),
                    Outcome::Refused(Refusal::StoragePoisoned)
                );
                f.parameters.push(ParameterChange {
                    id: 8,
                    sample_offset: 0,
                    value: 0.25,
                });
                let retained = pending_flush_snapshot(&f);
                let mut pcm = buffers(4);
                pcm.outputs[0].channels[0].fill(9.0);
                assert!(matches!(
                    f.fields().process_bus_audio(&mut pcm),
                    Err(Error::NativeOutput(
                        crate::error::NativeOutputError::StoragePoisoned
                    ))
                ));
                assert_eq!(pcm.outputs[0].channels[0], [9.0; 4]);
                assert!(matches!(
                    f.fields().process_bus_audio_with_note_events(&mut pcm, &[]),
                    Err(Error::NativeOutput(
                        crate::error::NativeOutputError::StoragePoisoned
                    ))
                ));
                assert_eq!(pcm.outputs[0].channels[0], [9.0; 4]);
                let mut flat = AudioBuffers::new(0, 1, 4, 48_000.0);
                flat.outputs[0].fill(9.0);
                assert!(matches!(
                    f.fields()
                        .process_buffer_view(&mut CallerAudioBuffers::Flat(&mut flat)),
                    Err(Error::NativeOutput(
                        crate::error::NativeOutputError::StoragePoisoned
                    ))
                ));
                assert_eq!(flat.outputs[0], [9.0; 4]);
                assert_eq!(pending_flush_snapshot(&f), retained);
                assert_eq!(f.observed.lock().unwrap().calls, 1);
                // Recover guards only to inspect retained evidence, never to
                // clear or resume the production output owner.
                if fault == 2 {
                    let queues = match f
                        .data
                        .as_ref()
                        .unwrap()
                        .output_param_changes
                        .legacy()
                        .queues
                        .lock()
                    {
                        Err(error) => error.into_inner(),
                        Ok(_) => panic!("actual poison retained"),
                    };
                    assert_eq!(queues[0].points.lock().unwrap().len(), 1);
                } else {
                    let events = match f.output.events.lock() {
                        Err(error) => error.into_inner(),
                        Ok(_) => panic!("actual poison retained"),
                    };
                    assert_eq!(events.len(), 1);
                }
            }
        }
    }

    #[test]
    fn pending_parameter_flush_preserves_legacy_arriving_inside_native_call() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        let mut f = Fixture::new();
        f.parameters.push(ParameterChange {
            id: 7,
            sample_offset: 0,
            value: 0.5,
        });
        f.inject_legacy.store(true, Ordering::Relaxed);
        assert_eq!(
            f.fields().flush_pending_parameter_changes().unwrap(),
            Outcome::Flushed
        );
        assert_eq!(unsafe { f.input.getEventCount() }, 1);
        assert_eq!(
            f.fields().flush_pending_parameter_changes().unwrap(),
            Outcome::Refused(Refusal::PendingEvents)
        );
        assert_eq!(unsafe { f.input.getEventCount() }, 1);
        assert_eq!(f.observed.lock().unwrap().calls, 1);
        assert!(f.parameters.is_empty());
    }
    #[test]
    fn pending_parameter_flush_restart_policy_applies_before_empty_and_publication() {
        use crate::plugin::{
            PendingParameterFlushOutcome as Outcome, PendingParameterFlushRefusal as Refusal,
        };
        for empty in [false, true] {
            for flags in [0, 4, 1, 2, 8, 16, 20, 12, 32, 1 << 30] {
                let mut f = Fixture::new();
                let handler =
                    ComWrapper::new(ComponentHandler::new(Arc::new(Mutex::new(Vec::new()))));
                assert_eq!(unsafe { handler.restartComponent(flags) }, kResultOk);
                f.handler = Some(handler.clone());
                let input = f.data.as_ref().unwrap().input_param_changes.clone();
                input.enqueue(99, 2, 0.125);
                input.clear_all();
                let old = input.queues.lock().unwrap()[0]
                    .to_com_ptr::<IParamValueQueue>()
                    .unwrap();
                if !empty {
                    f.parameters.push(ParameterChange {
                        id: 7,
                        sample_offset: 0,
                        value: 0.75,
                    });
                }
                let before = pending_flush_snapshot(&f);
                let source = handler.editor_event_source_status();
                let cohort = handler.pending_restart_cohort();
                let result = f.fields().flush_pending_parameter_changes().unwrap();
                if matches!(flags, 0 | 4) {
                    assert_eq!(
                        result,
                        if empty {
                            Outcome::NoPending
                        } else {
                            Outcome::Flushed
                        }
                    );
                    assert_eq!(f.observed.lock().unwrap().calls, usize::from(!empty));
                } else {
                    assert_eq!(result, Outcome::Refused(Refusal::RestartRequired));
                    assert_eq!(pending_flush_snapshot(&f), before);
                    assert_eq!(
                        input.queues.lock().unwrap()[0]
                            .as_com_ref::<IParamValueQueue>()
                            .unwrap()
                            .as_ptr(),
                        old.as_ptr()
                    );
                    assert_eq!(f.observed.lock().unwrap().calls, 0);
                }
                assert_eq!(handler.editor_event_source_status(), source);
                assert_eq!(handler.pending_restart_cohort(), cohort);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unnecessary_cast)]
mod restored_audio_activation_tests {
    use super::*;
    use vst3::{Class, ComRef};

    struct Probe {
        inputs: Vec<bool>,
        outputs: Vec<bool>,
        restored: Option<(Vec<bool>, Vec<bool>)>,
        bus_calls: Vec<(i32, i32, bool)>,
        fail_bus: Option<(i32, i32)>,
        apply_result: tresult,
        setup_result: tresult,
        stop_processing_result: tresult,
        deactivate_result: tresult,
        audio_info_failure: bool,
        audio_channels: i32,
        event_default_active: bool,
        arrangement_queries: usize,
        lifecycle: Vec<(&'static str, i32)>,
        stop_calls: Vec<(&'static str, i32)>,
        setup_modes: Vec<i32>,
        restored_audio_channels: Option<i32>,
        setups: usize,
        dsp_calls: usize,
        copy_main_audio: bool,
        active: bool,
        processing: bool,
    }
    struct Component(Arc<Mutex<Probe>>);
    impl Class for Component {
        type Interfaces = (IComponent, IAudioProcessor);
    }
    impl IPluginBaseTrait for Component {
        unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
            kResultOk
        }
        unsafe fn terminate(&self) -> tresult {
            kResultOk
        }
    }
    impl IComponentTrait for Component {
        unsafe fn getControllerClassId(&self, _: *mut TUID) -> tresult {
            kNotImplemented
        }
        unsafe fn setIoMode(&self, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getBusCount(&self, media: i32, direction: i32) -> i32 {
            let p = self.0.lock().unwrap();
            if media == kEvent as i32 {
                return i32::from(direction == kInput as i32);
            }
            assert_eq!(media, kAudio as i32);
            if direction == kInput as i32 {
                p.inputs.len() as i32
            } else {
                p.outputs.len() as i32
            }
        }
        unsafe fn getBusInfo(
            &self,
            media: i32,
            direction: i32,
            index: i32,
            info: *mut BusInfo,
        ) -> tresult {
            let p = self.0.lock().unwrap();
            if media == kAudio as i32 && p.audio_info_failure {
                return kResultFalse;
            }
            let defaults = if direction == kInput as i32 {
                &p.inputs
            } else {
                &p.outputs
            };
            let default_active = if media == kEvent as i32 {
                if direction != kInput as i32 || index != 0 {
                    return kResultFalse;
                }
                p.event_default_active
            } else {
                let Some(&value) = usize::try_from(index).ok().and_then(|i| defaults.get(i)) else {
                    return kResultFalse;
                };
                value
            };
            // SAFETY: caller supplies initialized SDK output storage for this COM call.
            let info = unsafe { &mut *info };
            *info = unsafe { std::mem::zeroed() };
            info.mediaType = media;
            info.direction = direction;
            info.channelCount = if media == kAudio as i32 {
                p.audio_channels
            } else {
                16
            };
            info.busType = if index == 0 {
                BusTypes_::kMain as i32
            } else {
                BusTypes_::kAux as i32
            };
            info.flags = if default_active {
                sdk_flag_bits::DEFAULT_BUS_ACTIVE
            } else {
                0
            };
            kResultOk
        }
        unsafe fn getRoutingInfo(&self, _: *mut RoutingInfo, _: *mut RoutingInfo) -> tresult {
            kNotImplemented
        }
        unsafe fn activateBus(
            &self,
            media: i32,
            direction: i32,
            index: i32,
            active: u8,
        ) -> tresult {
            let mut p = self.0.lock().unwrap();
            if media == kEvent as i32 {
                assert!(!p.active && !p.processing);
                assert_eq!((direction, index), (kInput as i32, 0));
                p.lifecycle.push(("event_ack", i32::from(active)));
                return kResultOk;
            }
            assert_eq!(media, kAudio as i32, "known native media");
            p.lifecycle.push(("audio_ack", i32::from(active)));
            assert!(
                !p.active && !p.processing,
                "activation belongs to cold setup"
            );
            let count = if direction == kInput as i32 {
                p.inputs.len()
            } else {
                p.outputs.len()
            };
            assert!(
                index >= 0 && (index as usize) < count,
                "removed buses receive no native call"
            );
            p.bus_calls.push((direction, index, active != 0));
            if p.fail_bus == Some((direction, index)) {
                kResultFalse
            } else {
                kResultOk
            }
        }
        unsafe fn setActive(&self, active: u8) -> tresult {
            let mut p = self.0.lock().unwrap();
            if active != 0
                || p.stop_processing_result == kResultOk
                || p.stop_processing_result == kNotImplemented
            {
                assert!(!p.processing, "stop DSP before changing component activity");
            }
            if active == 0 {
                // Deliberately refused stops must expose the host's call order
                // to Rust assertions, never panic across the generated COM ABI.
                p.stop_calls.push(("set_active", 0));
                if p.deactivate_result != kResultOk {
                    return p.deactivate_result;
                }
            }
            p.active = active != 0;
            kResultOk
        }
        unsafe fn setState(&self, _: *mut IBStream) -> tresult {
            let mut p = self.0.lock().unwrap();
            assert!(!p.active && !p.processing);
            p.lifecycle.push(("set_state", 0));
            if let Some((inputs, outputs)) = p.restored.take() {
                p.inputs = inputs;
                p.outputs = outputs;
            }
            if let Some(channels) = p.restored_audio_channels.take() {
                p.audio_channels = channels;
            }
            p.apply_result
        }
        unsafe fn getState(&self, _: *mut IBStream) -> tresult {
            kNotImplemented
        }
    }
    impl IAudioProcessorTrait for Component {
        unsafe fn setBusArrangements(&self, _: *mut u64, _: i32, _: *mut u64, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getBusArrangement(&self, _: i32, _: i32, arrangement: *mut u64) -> tresult {
            let mut p = self.0.lock().unwrap();
            p.arrangement_queries += 1;
            unsafe {
                *arrangement = if p.audio_channels == 1 {
                    crate::audio::SpeakerArrangement::MONO.raw()
                } else {
                    crate::audio::SpeakerArrangement::STEREO.raw()
                };
            }
            kResultOk
        }
        unsafe fn canProcessSampleSize(&self, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getLatencySamples(&self) -> u32 {
            0
        }
        unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
            let mut p = self.0.lock().unwrap();
            assert!(!p.active && !p.processing);
            p.lifecycle
                .push(("setup", unsafe { (*setup).maxSamplesPerBlock }));
            p.setup_modes.push(unsafe { (*setup).processMode });
            p.setups += 1;
            p.setup_result
        }
        unsafe fn setProcessing(&self, processing: u8) -> tresult {
            let mut p = self.0.lock().unwrap();
            if processing != 0 {
                assert!(p.active);
            } else {
                p.stop_calls.push(("set_processing", 0));
                let result = p.stop_processing_result;
                if result != kResultOk && result != kNotImplemented {
                    return result;
                }
                p.processing = false;
                return result;
            }
            p.processing = true;
            kResultOk
        }
        unsafe fn process(&self, data: *mut ProcessData) -> tresult {
            let mut p = self.0.lock().unwrap();
            assert!(p.active && p.processing);
            let data = unsafe { &*data };
            assert_eq!(data.numInputs as usize, p.inputs.len());
            if p.inputs.is_empty() {
                assert!(data.inputs.is_null());
            }
            if p.copy_main_audio {
                // SAFETY: the host passed live main buses for this fixture.
                // Check the descriptor widths before following the channel rows.
                let input = unsafe { &*data.inputs };
                let output = unsafe { &mut *data.outputs };
                if input.numChannels != p.audio_channels || output.numChannels != p.audio_channels {
                    return kResultFalse;
                }
                for channel in 0..p.audio_channels as usize {
                    let frames = data.numSamples as usize;
                    unsafe {
                        if data.symbolicSampleSize == ProcessingSampleSize::F64.symbolic() {
                            ptr::copy_nonoverlapping(
                                *input.__field0.channelBuffers64.add(channel),
                                *output.__field0.channelBuffers64.add(channel),
                                frames,
                            );
                        } else {
                            ptr::copy_nonoverlapping(
                                *input.__field0.channelBuffers32.add(channel),
                                *output.__field0.channelBuffers32.add(channel),
                                frames,
                            );
                        }
                    }
                }
                output.silenceFlags = 0;
            }
            p.dsp_calls += 1;
            kResultOk
        }
        unsafe fn getTailSamples(&self) -> u32 {
            0
        }
    }

    struct ReleaseWitness {
        parent: ComPtr<IComponent>,
        role: &'static str,
        observations: Arc<Mutex<Vec<(&'static str, u32)>>>,
    }
    impl Drop for ReleaseWitness {
        fn drop(&mut self) {
            // This witness owns an independent parent reference, so even the
            // broken release order is memory-safe. Observe, never assert in COM.
            // FUnknown is the common prefix of IComponent.
            let parent = self.parent.as_ptr().cast::<FUnknown>();
            // SAFETY: the owned parent reference spans both balanced vtable calls.
            let count = unsafe { ((*(*parent).vtbl).addRef)(parent) };
            unsafe {
                ((*(*parent).vtbl).release)(parent);
            }
            self.observations.lock().unwrap().push((self.role, count));
        }
    }
    struct ReleaseProcessor {
        _witness: ReleaseWitness,
    }
    impl Class for ReleaseProcessor {
        type Interfaces = (IAudioProcessor,);
    }
    impl IAudioProcessorTrait for ReleaseProcessor {
        unsafe fn setBusArrangements(&self, _: *mut u64, _: i32, _: *mut u64, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getBusArrangement(&self, _: i32, _: i32, _: *mut u64) -> tresult {
            kNotImplemented
        }
        unsafe fn canProcessSampleSize(&self, _: i32) -> tresult {
            kResultOk
        }
        unsafe fn getLatencySamples(&self) -> u32 {
            0
        }
        unsafe fn setupProcessing(&self, _: *mut ProcessSetup) -> tresult {
            kResultOk
        }
        unsafe fn setProcessing(&self, _: u8) -> tresult {
            kResultOk
        }
        unsafe fn process(&self, _: *mut ProcessData) -> tresult {
            kNotImplemented
        }
        unsafe fn getTailSamples(&self) -> u32 {
            0
        }
    }
    struct ReleasePoint {
        _witness: ReleaseWitness,
    }
    impl Class for ReleasePoint {
        type Interfaces = (IConnectionPoint,);
    }
    impl IConnectionPointTrait for ReleasePoint {
        unsafe fn connect(&self, _: *mut IConnectionPoint) -> tresult {
            kResultOk
        }
        unsafe fn disconnect(&self, _: *mut IConnectionPoint) -> tresult {
            kResultOk
        }
        unsafe fn notify(&self, _: *mut IMessage) -> tresult {
            kResultOk
        }
    }

    #[test]
    fn plugin_drop_releases_dependent_interfaces_before_component_anchor() {
        let mut fixture = Fixture::with_preparation(
            vec![true],
            vec![true],
            crate::host::PluginLoadPreparation::Deferred,
            None,
        );
        let observations = Arc::new(Mutex::new(Vec::new()));
        let witness = |role| ReleaseWitness {
            parent: fixture.plugin.component.clone(),
            role,
            observations: Arc::clone(&observations),
        };
        let processor = ComWrapper::new(ReleaseProcessor {
            _witness: witness("processor"),
        })
        .to_com_ptr::<IAudioProcessor>()
        .unwrap();
        let component_point = ComWrapper::new(ReleasePoint {
            _witness: witness("component_point"),
        })
        .to_com_ptr::<IConnectionPoint>()
        .unwrap();
        let controller_point = ComWrapper::new(ReleasePoint {
            _witness: witness("controller_point"),
        })
        .to_com_ptr::<IConnectionPoint>()
        .unwrap();
        fixture.plugin.processor = processor;
        // SAFETY: both live, owned endpoints implement inert connect/disconnect callbacks.
        fixture.plugin.connection =
            unsafe { ConnectionPair::connect(component_point, controller_point) };
        assert!(fixture.plugin.connection.is_some());
        drop(fixture);
        let observations = observations.lock().unwrap();
        assert_eq!(
            observations.len(),
            3,
            "all final native Release callbacks returned"
        );
        // One parent field + three witness-owned refs + the temporary addRef.
        assert_eq!(observations[0], ("processor", 5));
        let mut point_counts = observations[1..]
            .iter()
            .map(|(_, count)| *count)
            .collect::<Vec<_>>();
        point_counts.sort_unstable();
        assert_eq!(
            point_counts,
            [3, 4],
            "parent anchor remains for both endpoints"
        );
    }

    #[test]
    fn failed_load_guard_releases_connection_interfaces_before_component_anchor() {
        let fixture = Fixture::with_preparation(
            vec![true],
            vec![true],
            crate::host::PluginLoadPreparation::Deferred,
            None,
        );
        // A fresh, independent native object, not the fixture's terminated one.
        let parent = ComWrapper::new(Component(Arc::clone(&fixture.probe)))
            .to_com_ptr::<IComponent>()
            .unwrap();
        drop(fixture);
        assert_eq!(unsafe { parent.initialize(ptr::null_mut()) }, kResultOk);
        let observations = Arc::new(Mutex::new(Vec::new()));
        let point = |role| {
            ComWrapper::new(ReleasePoint {
                _witness: ReleaseWitness {
                    parent: parent.clone(),
                    role,
                    observations: Arc::clone(&observations),
                },
            })
            .to_com_ptr::<IConnectionPoint>()
            .unwrap()
        };
        let component_point = point("component_point");
        let controller_point = point("controller_point");
        let mut guard = InitializedComponent::new(parent);
        // SAFETY: the fresh initialized parent and both owned inert endpoints live.
        guard.attach_connection(unsafe {
            ConnectionPair::connect(component_point, controller_point)
        });
        drop(guard);
        let observations = observations.lock().unwrap();
        let mut counts = observations
            .iter()
            .map(|(_, count)| *count)
            .collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(
            counts,
            [3, 4],
            "failed-load parent spans both final Release callbacks"
        );
    }

    // No module is loaded by these controls. Only the real COM-backed PluginImpl
    // lifecycle is exercised; this wrapper contributes no fake factory or DSP.
    struct NoModule;
    impl VstModule for NoModule {
        fn visit_owned_storage(
            &self,
            _: &mut dyn crate::host_storage::HostStorageVisitor,
        ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
            Ok(())
        }
        fn get_factory(&self) -> Result<*mut IPluginFactory> {
            panic!("no module factory in COM lifecycle control")
        }
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("COM lifecycle control")
        }
    }

    struct ModuleRetirementWitness {
        component: ComPtr<IComponent>,
        refs_at_retirement: Arc<std::sync::atomic::AtomicU32>,
    }
    impl VstModule for ModuleRetirementWitness {
        fn visit_owned_storage(
            &self,
            _: &mut dyn crate::host_storage::HostStorageVisitor,
        ) -> std::result::Result<(), crate::host_storage::HostStorageError> {
            Ok(())
        }
        fn get_factory(&self) -> Result<*mut IPluginFactory> {
            panic!("no factory in module retirement witness")
        }
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("COM retirement witness")
        }
    }
    impl Drop for ModuleRetirementWitness {
        fn drop(&mut self) {
            // This witness retains the one reference needed to inspect the
            // real COM count safely. All instance/temporary refs must be gone.
            let parent = self.component.as_ptr().cast::<FUnknown>();
            // SAFETY: IComponent has the FUnknown prefix and this witness owns
            // an independent reference across both balanced native calls.
            let count = unsafe { ((*(*parent).vtbl).addRef)(parent) };
            unsafe { ((*(*parent).vtbl).release)(parent) };
            self.refs_at_retirement
                .store(count - 1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn completed_construction_handoff_retires_guard_refs_before_module_owner() {
        let mut fixture = Fixture::with_preparation(
            vec![true],
            vec![true],
            crate::host::PluginLoadPreparation::Deferred,
            None,
        );
        let observed = Arc::new(std::sync::atomic::AtomicU32::new(0));
        fixture.plugin._module = Box::new(ModuleRetirementWitness {
            component: fixture.plugin.component.clone(),
            refs_at_retirement: Arc::clone(&observed),
        });
        let mut guard = InitializedComponent::new(fixture.plugin.component.clone());
        guard.attach_controller(None, false);
        // Exercise the actual load constructor's ownership handoff. Dropping
        // the assembled owner models a fallible final load-preparation step.
        let _connection = guard.take_connection();
        drop(fixture);
        assert_eq!(
            observed.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "only the witness reference may remain when module ownership retires"
        );
    }
    struct Fixture {
        plugin: PluginImpl,
        probe: Arc<Mutex<Probe>>,
    }
    #[test]
    fn stopped_audio_replacement_preserves_com_owners_and_bounds_overlapping_pcm() {
        use super::super::data_exchange::{
            measure_host_allocator_operations_for_test, visit_host_allocator_events_for_test,
        };
        use crate::audio::{ProcessingResourceBounds, SpeakerArrangement};
        use crate::error::ProcessingResourceError;

        let bounds = ProcessingResourceBounds::new(2, 2, 6, 16).unwrap();
        for (sample_size, second_input_active) in [
            (ProcessingSampleSize::F32, false),
            (ProcessingSampleSize::F64, true),
        ] {
            let mut f = Fixture::with_preparation(
                vec![true, second_input_active],
                vec![true],
                crate::host::PluginLoadPreparation::Deferred,
                Some(bounds),
            );
            f.plugin.bus_activation.audio_inputs = vec![true, second_input_active];
            f.plugin.bus_activation.audio_outputs = vec![true];
            f.plugin.sample_size = sample_size;
            f.plugin.setup_processing().unwrap();
            let mut caller = f.buffers();
            let owners = |plugin: &PluginImpl| {
                let data = plugin.process_data.as_ref().unwrap();
                (
                    &data.process_data as *const ProcessData,
                    &data.process_context as *const ProcessContext,
                    data.input_param_changes
                        .as_com_ref::<IParameterChanges>()
                        .unwrap()
                        .as_ptr(),
                    data.output_param_changes.as_ptr(),
                    data.active_note_events
                        .as_com_ref::<IEventList>()
                        .unwrap()
                        .as_ptr(),
                )
            };
            let original_owners = owners(&f.plugin);
            let original_inputs = f.plugin.process_data.as_ref().unwrap().process_data.inputs;
            let original_caller = caller.inputs[0].channels[0].as_ptr();
            let inputs = [SpeakerArrangement::MONO; 2];
            let outputs = [SpeakerArrangement::MONO];
            let quote = bounds
                .stopped_audio_replacement_bytes(&inputs, &outputs, f.plugin.block_size)
                .unwrap();
            let (denied, ops) = measure_host_allocator_operations_for_test(|| {
                f.plugin
                    .replace_stopped_audio_buffers(&mut caller, &inputs, &outputs, quote - 1)
            });
            assert!(matches!(
                denied,
                Err(Error::ProcessingResources(
                    ProcessingResourceError::ReplacementGrant
                ))
            ));
            assert_eq!(ops, 0);
            // The component still exposes stereo. A valid grant does not authorize
            // allocation for a different mask or changes to either retained owner.
            assert!(f
                .plugin
                .replace_stopped_audio_buffers(&mut caller, &inputs, &outputs, quote)
                .is_err());
            assert_eq!(owners(&f.plugin), original_owners);
            assert_eq!(
                f.plugin.process_data.as_ref().unwrap().process_data.inputs,
                original_inputs
            );
            assert_eq!(caller.inputs[0].channels[0].as_ptr(), original_caller);
            f.probe.lock().unwrap().audio_channels = 1;
            let mut new_bytes = 0;
            let mut retired = false;
            let receipt = visit_host_allocator_events_for_test(
                || {
                    f.plugin
                        .replace_stopped_audio_buffers(&mut caller, &inputs, &outputs, quote)
                },
                |operation, _, bytes, _| match operation {
                    1 => {
                        assert!(
                            !retired,
                            "all new audio storage is staged before retirement"
                        );
                        new_bytes += bytes;
                    }
                    2 => retired = true,
                    _ => panic!("unexpected audio replacement allocator operation {operation}"),
                },
            )
            .unwrap();
            assert!(retired && new_bytes > 0 && new_bytes <= quote);
            assert_eq!(receipt, new_bytes);
            if sample_size == ProcessingSampleSize::F64 {
                assert_eq!(new_bytes, quote, "all f64 channels active");
            }
            assert_eq!(owners(&f.plugin), original_owners);
            assert_ne!(
                f.plugin.process_data.as_ref().unwrap().process_data.inputs,
                original_inputs
            );
            assert_ne!(caller.inputs[0].channels[0].as_ptr(), original_caller);
            assert_eq!(caller.inputs[0].channels.len(), 1);
            assert_eq!(caller.inputs[1].active, second_input_active);
            assert_eq!(caller.outputs[0].channels.len(), 1);

            f.probe.lock().unwrap().copy_main_audio = true;
            f.plugin.activate_configuration_stopped().unwrap();
            assert!(f
                .plugin
                .replace_stopped_audio_buffers(&mut caller, &inputs, &outputs, quote)
                .is_err());
            f.plugin.start_processing().unwrap();
            caller.inputs[0].channels[0].fill(0.375);
            f.plugin.process_buses(&mut caller).unwrap();
            assert!(caller.outputs[0].channels[0]
                .iter()
                .all(|&sample| sample == 0.375));
            let probe = f.probe.lock().unwrap();
            assert_eq!(probe.setups, 1);
            assert_eq!(probe.dsp_calls, 1);
        }
    }

    impl Fixture {
        fn new(inputs: Vec<bool>, outputs: Vec<bool>) -> Self {
            Self::with_preparation(
                inputs,
                outputs,
                crate::host::PluginLoadPreparation::Eager,
                None,
            )
        }
        fn with_preparation(
            inputs: Vec<bool>,
            outputs: Vec<bool>,
            preparation: crate::host::PluginLoadPreparation,
            bounds: Option<crate::audio::ProcessingResourceBounds>,
        ) -> Self {
            Self::with_initial_mode(
                inputs,
                outputs,
                preparation,
                bounds,
                crate::plugin::ProcessMode::Offline,
            )
        }
        fn with_initial_mode(
            inputs: Vec<bool>,
            outputs: Vec<bool>,
            preparation: crate::host::PluginLoadPreparation,
            bounds: Option<crate::audio::ProcessingResourceBounds>,
            initial_process_mode: crate::plugin::ProcessMode,
        ) -> Self {
            let activation = if preparation == crate::host::PluginLoadPreparation::Deferred {
                BusActivationState::default()
            } else {
                BusActivationState {
                    audio_inputs: inputs.clone(),
                    audio_outputs: outputs.clone(),
                    event_inputs: vec![EventBusActivation {
                        role: crate::audio::NativeEventBusRole::Main,
                        channel_count: 16,
                        active: true,
                    }],
                    ..BusActivationState::default()
                }
            };
            let probe = Arc::new(Mutex::new(Probe {
                inputs,
                outputs,
                restored: None,
                bus_calls: vec![],
                fail_bus: None,
                apply_result: kResultOk,
                setup_result: kResultOk,
                stop_processing_result: kResultOk,
                deactivate_result: kResultOk,
                audio_info_failure: false,
                audio_channels: 2,
                event_default_active: false,
                arrangement_queries: 0,
                lifecycle: Vec::with_capacity(64),
                stop_calls: Vec::with_capacity(8),
                setup_modes: Vec::with_capacity(64),
                restored_audio_channels: None,
                setups: 0,
                dsp_calls: 0,
                copy_main_audio: false,
                active: false,
                processing: false,
            }));
            let component = ComWrapper::new(Component(Arc::clone(&probe)));
            let resize = Arc::new(Mutex::new(None));
            #[cfg(target_os = "linux")]
            let run_loop = Arc::new(Mutex::new(RunLoopRegistry::new()));
            #[cfg(target_os = "linux")]
            let frame = create_host_plug_frame(Arc::clone(&resize), Arc::clone(&run_loop));
            #[cfg(not(target_os = "linux"))]
            let frame = create_host_plug_frame(Arc::clone(&resize));
            let mut plugin = PluginImpl {
                component: component.to_com_ptr::<IComponent>().unwrap(),
                processor: component.to_com_ptr::<IAudioProcessor>().unwrap(),
                controller: None,
                single_component: true,
                info: PluginInfo {
                    path: "COM lifecycle control".into(),
                    name: "control".into(),
                    vendor: "owned".into(),
                    version: "1".into(),
                    category: "Fx".into(),
                    uid: "control".into(),
                    audio_inputs: 0,
                    audio_outputs: 1,
                    has_midi_input: true,
                    has_midi_output: false,
                    has_gui: false,
                },
                compatibility: vec![],
                is_active: false,
                is_processing: false,
                sample_rate: 48_000.0,
                block_size: 4,
                applied_setup: None,
                tempo: 120.0,
                time_sig_numerator: 4,
                time_sig_denominator: 4,
                playing: true,
                process_mode: initial_process_mode,
                process_context_requirements: None,
                prefetchable_support: None,
                sample_size: ProcessingSampleSize::F32,
                bus_activation: activation,
                next_note_id: 1,
                active_notes: Vec::new(),
                ordinary_note_counts: [0; MIDI_CHANNEL_COUNT * 128],
                midi_mapping_cache: MidiMappingCache::default(),
                dirty_caches: DirtyCaches::default(),
                unit_cache: Mutex::new(None),
                process_data: None,
                processing_resource_bounds: bounds,
                load_preparation: preparation,
                component_handler: None,
                connection: None,
                pending_param_changes: Vec::new(),
                gui_param_changes_for_host: Arc::new(Mutex::new(Vec::new())),
                output_param_feedback: Arc::new(ArrayQueue::new(4)),
                deferred_controller_sync: ArrayQueue::new(4),
                input_events: create_event_list(),
                output_events: create_event_list(),
                chunk_events: Vec::with_capacity(MAX_QUEUED_EVENTS),
                output_events_owned: Arc::new(ArrayQueue::new(4)),
                native_editor_owner: crate::plugin::NativeEditorAttachmentOwner::issue().unwrap(),
                plugin_view: EditorAttachment::Empty,
                editor_scale_factor: 1.0,
                plug_frame: frame,
                editor_resize: resize,
                #[cfg(target_os = "linux")]
                run_loop,
                _module: Box::new(NoModule),
                _host_app: super::super::com_implementations::create_host_application(),
                control_thread: thread::current().id(),
            };
            if preparation == crate::host::PluginLoadPreparation::Eager {
                plugin.setup_processing().unwrap();
            }
            Self { plugin, probe }
        }
        fn restore(&mut self, inputs: Vec<bool>, outputs: Vec<bool>) -> Result<()> {
            {
                let mut p = self.probe.lock().unwrap();
                p.restored = Some((inputs, outputs));
                p.bus_calls.clear();
            }
            let state = encode_state_snapshot(&StateSnapshot {
                component: vec![1],
                controller: None,
            })
            .unwrap();
            self.plugin
                .load_state_with_context(&state, &StateContext::Project)
        }
        fn buffers(&self) -> BusAudioBuffers {
            BusAudioBuffers::new(&self.plugin.audio_bus_layout().unwrap(), 4, 48_000.0)
        }
        fn checked_process(&mut self) -> Result<()> {
            let mut buffers = self.buffers();
            self.plugin
                .process_bus_audio_with_note_events(&mut buffers, &[])
        }
        fn assert_unready(&mut self) {
            assert!(!self.plugin.is_active && !self.plugin.is_processing);
            assert!(self.plugin.applied_setup.is_none());
            assert!(self.plugin.bus_activation.event_readiness.is_none());
            let mut buffers = self.buffers();
            assert!(matches!(
                self.plugin.process_buses(&mut buffers),
                Err(Error::NotProcessing)
            ));
            assert!(matches!(
                self.plugin
                    .process_bus_audio_with_note_events(&mut buffers, &[]),
                Err(Error::NotProcessing)
            ));
            assert_eq!(self.probe.lock().unwrap().dsp_calls, 0);
        }
    }

    #[test]
    fn stop_processing_refusal_preserves_flags_notes_and_skips_deactivation() {
        for result in [kResultFalse, kInvalidArgument] {
            let mut f = Fixture::new(vec![true], vec![true]);
            f.plugin.start_processing().unwrap();
            assert!(matches!(
                &f.plugin.bus_activation.event_readiness,
                Some(Ok(()))
            ));
            let notes = vec![(17, 0, 60), (23, 2, 72)];
            f.plugin.active_notes = notes.clone();
            let lifecycle = f.probe.lock().unwrap().lifecycle.clone();
            f.probe.lock().unwrap().stop_processing_result = result;
            let stopped = f.plugin.stop_processing();
            let (calls, processing, active, after_lifecycle, dsp_calls) = {
                let p = f.probe.lock().unwrap();
                (
                    p.stop_calls.clone(),
                    p.processing,
                    p.active,
                    p.lifecycle.clone(),
                    p.dsp_calls,
                )
            };
            assert_eq!(
                calls,
                [("set_processing", 0)],
                "failed notification must not reach deactivation ({result:#x})"
            );
            assert!(stopped.is_err(), "failed stop must propagate ({result:#x})");
            assert!(f.plugin.is_processing && f.plugin.is_active);
            assert!(processing && active);
            assert!(f.plugin.bus_activation.event_readiness.is_none());
            assert_eq!(f.plugin.active_notes, notes);
            assert_eq!(
                after_lifecycle, lifecycle,
                "no reconfiguration or reset on failure"
            );
            assert_eq!(dsp_calls, 0);
        }
    }

    #[test]
    fn stop_deactivation_refusal_preserves_partial_flags_and_notes() {
        for processing_result in [kResultOk, kNotImplemented] {
            for result in [kResultFalse, kNotImplemented, kInvalidArgument] {
                let mut f = Fixture::new(vec![true], vec![true]);
                f.plugin.start_processing().unwrap();
                assert!(matches!(
                    &f.plugin.bus_activation.event_readiness,
                    Some(Ok(()))
                ));
                let notes = vec![(17, 0, 60), (23, 2, 72)];
                f.plugin.active_notes = notes.clone();
                let lifecycle = f.probe.lock().unwrap().lifecycle.clone();
                {
                    let mut p = f.probe.lock().unwrap();
                    p.stop_processing_result = processing_result;
                    p.deactivate_result = result;
                }
                let stopped = f.plugin.stop_processing();
                let (calls, processing, active, after_lifecycle, dsp_calls) = {
                    let p = f.probe.lock().unwrap();
                    (
                        p.stop_calls.clone(),
                        p.processing,
                        p.active,
                        p.lifecycle.clone(),
                        p.dsp_calls,
                    )
                };
                assert_eq!(calls, [("set_processing", 0), ("set_active", 0)]);
                assert!(
                    stopped.is_err(),
                    "failed deactivation must propagate ({result:#x})"
                );
                assert!(!f.plugin.is_processing && f.plugin.is_active);
                assert!(!processing && active);
                assert!(f.plugin.bus_activation.event_readiness.is_none());
                assert_eq!(f.plugin.active_notes, notes);
                assert_eq!(
                    after_lifecycle, lifecycle,
                    "no rollback or reset after accepted stop"
                );
                assert_eq!(dsp_calls, 0);
            }
        }
    }

    #[test]
    fn stop_accepted_notifications_deactivate_clear_notes_and_repeat_without_com() {
        assert_eq!(
            kResultTrue, kResultOk,
            "the SDK's True and Ok share one result value"
        );
        for result in [kResultOk, kNotImplemented] {
            let mut f = Fixture::new(vec![true], vec![true]);
            f.plugin.start_processing().unwrap();
            assert!(matches!(
                &f.plugin.bus_activation.event_readiness,
                Some(Ok(()))
            ));
            f.plugin.active_notes = vec![(17, 0, 60), (23, 2, 72)];
            f.probe.lock().unwrap().stop_processing_result = result;
            f.plugin
                .stop_processing()
                .expect("accepted stop and deactivation");
            assert!(!f.plugin.is_processing && !f.plugin.is_active);
            assert!(f.plugin.bus_activation.event_readiness.is_none());
            assert!(f.plugin.active_notes.is_empty());
            let (calls, processing, active, dsp_calls) = {
                let p = f.probe.lock().unwrap();
                (p.stop_calls.clone(), p.processing, p.active, p.dsp_calls)
            };
            assert_eq!(calls, [("set_processing", 0), ("set_active", 0)]);
            assert!(!processing && !active);
            assert_eq!(dsp_calls, 0);
            f.plugin
                .stop_processing()
                .expect("an already stopped owner is a no-op");
            let repeated_calls = f.probe.lock().unwrap().stop_calls.clone();
            assert_eq!(repeated_calls, calls);
        }
    }

    #[test]
    fn audio_restore_keeps_large_zero_channel_and_arrangement_fallback_layouts() {
        for info_fails in [false, true] {
            let mut f = Fixture::new(vec![], vec![true]);
            {
                let mut p = f.probe.lock().unwrap();
                p.audio_info_failure = info_fails;
                p.audio_channels = 0;
            }
            f.restore(vec![false; 33], vec![false]).unwrap();
            assert_eq!(f.plugin.bus_activation.audio_inputs, vec![false; 33]);
            assert_eq!(f.plugin.bus_activation.audio_outputs, [true]);
            let data = f.plugin.process_data.as_ref().unwrap();
            assert_eq!(data.input_bus_buffers.len(), 33);
            assert_eq!(data.process_data.numInputs, 33);
            for bus in data
                .input_bus_buffers
                .iter()
                .chain(&data.output_bus_buffers)
            {
                assert_eq!(bus.numChannels, if info_fails { 2 } else { 0 });
            }
            assert_eq!(
                f.probe.lock().unwrap().arrangement_queries,
                if info_fails { 34 } else { 0 }
            );
            f.plugin.start_processing().unwrap();
            f.checked_process().unwrap();
            assert_eq!(f.probe.lock().unwrap().dsp_calls, 1);
        }
    }

    #[test]
    fn audio_restore_preserves_explicit_activation_and_new_bus_defaults() {
        let mut f = Fixture::new(vec![true, false], vec![true]);
        f.plugin
            .set_bus_active(
                crate::audio::MediaType::Audio,
                crate::audio::BusDirection::Input,
                0,
                false,
            )
            .unwrap();
        f.plugin
            .set_bus_active(
                crate::audio::MediaType::Audio,
                crate::audio::BusDirection::Input,
                1,
                true,
            )
            .unwrap();
        f.plugin.start_processing().unwrap();
        let event_rows = f.plugin.bus_activation.event_inputs.clone();
        let setups = f.probe.lock().unwrap().setups;
        f.restore(vec![false, false, true], vec![false]).unwrap();
        assert_eq!(f.plugin.bus_activation.audio_inputs, [false, true, true]);
        assert_eq!(f.plugin.bus_activation.audio_outputs, [true]);
        assert_eq!(f.plugin.bus_activation.event_inputs, event_rows);
        let p = f.probe.lock().unwrap();
        assert_eq!(
            p.bus_calls,
            [
                (kInput as i32, 0, false),
                (kInput as i32, 1, true),
                (kInput as i32, 2, true),
                (kOutput as i32, 0, true)
            ]
        );
        assert_eq!(
            p.setups,
            setups + 1,
            "same rate/block restore still prepares anew"
        );
        assert!(p.active && p.processing);
        drop(p);
        f.checked_process().unwrap();
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 1);
    }

    #[test]
    fn audio_restore_removes_inputs_and_reacknowledges_new_indices() {
        let mut f = Fixture::new(vec![true, false], vec![true]);
        f.plugin.start_processing().unwrap();
        f.restore(vec![], vec![true]).unwrap();
        assert!(f.plugin.bus_activation.audio_inputs.is_empty());
        assert_eq!(
            f.probe.lock().unwrap().bus_calls,
            [(kOutput as i32, 0, true)]
        );
        let data = f.plugin.process_data.as_ref().unwrap();
        assert_eq!(data.process_data.numInputs, 0);
        assert!(data.process_data.inputs.is_null());
        f.checked_process().unwrap();
        f.restore(vec![false, true], vec![false]).unwrap();
        assert_eq!(f.plugin.bus_activation.audio_inputs, [false, true]);
        assert_eq!(
            f.probe.lock().unwrap().bus_calls,
            [
                (kInput as i32, 0, false),
                (kInput as i32, 1, true),
                (kOutput as i32, 0, true)
            ]
        );
        f.checked_process().unwrap();
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 2);
    }

    #[test]
    fn audio_restore_late_activation_failure_requires_complete_retry() {
        let mut f = Fixture::new(vec![true, false], vec![true, false]);
        f.plugin.start_processing().unwrap();
        let setups = f.probe.lock().unwrap().setups;
        f.probe.lock().unwrap().fail_bus = Some((kOutput as i32, 1));
        let error = f
            .restore(vec![false, true, true], vec![false, true])
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("activateBus failed while preparing audio bus"));
        assert_eq!(
            f.plugin.bus_activation.audio_inputs,
            [true, false],
            "do not publish input prefix after output failure"
        );
        assert_eq!(f.plugin.bus_activation.audio_outputs, [true, false]);
        f.assert_unready();
        let first_calls = f.probe.lock().unwrap().bus_calls.clone();
        assert_eq!(first_calls.len(), 5);
        f.probe.lock().unwrap().bus_calls.clear();
        assert!(f.plugin.start_processing().is_err());
        assert_eq!(
            f.probe.lock().unwrap().bus_calls,
            first_calls,
            "retry must repeat every native ACK"
        );
        f.assert_unready();
        {
            let mut p = f.probe.lock().unwrap();
            p.fail_bus = None;
            p.bus_calls.clear();
        }
        f.plugin.start_processing().unwrap();
        assert_eq!(f.probe.lock().unwrap().bus_calls, first_calls);
        assert_eq!(f.probe.lock().unwrap().setups, setups + 1);
        assert_eq!(f.plugin.bus_activation.audio_inputs, [true, false, true]);
        f.checked_process().unwrap();
    }

    #[test]
    fn audio_restore_setup_failure_cannot_reuse_old_process_data() {
        let mut f = Fixture::new(vec![true], vec![true]);
        f.plugin.start_processing().unwrap();
        let old_data = &**f.plugin.process_data.as_ref().unwrap() as *const HostProcessData;
        f.probe.lock().unwrap().setup_result = kResultFalse;
        let error = f.restore(vec![], vec![true]).unwrap_err();
        assert!(error.to_string().contains("Failed to setup processing"));
        assert_eq!(
            &**f.plugin.process_data.as_ref().unwrap() as *const HostProcessData,
            old_data
        );
        f.assert_unready();
        assert!(
            f.plugin.start_processing().is_err(),
            "must not resume via the old applied_setup"
        );
        f.assert_unready();
        let setups = f.probe.lock().unwrap().setups;
        f.probe.lock().unwrap().setup_result = kResultOk;
        f.plugin.start_processing().unwrap();
        assert_eq!(f.probe.lock().unwrap().setups, setups + 1);
        assert_eq!(
            f.plugin
                .process_data
                .as_ref()
                .unwrap()
                .process_data
                .numInputs,
            0
        );
        f.checked_process().unwrap();
    }

    #[test]
    fn audio_restore_preserves_apply_error_before_preparation_error() {
        for activation_fails in [false, true] {
            let mut f = Fixture::new(vec![true], vec![true]);
            f.plugin.start_processing().unwrap();
            {
                let mut p = f.probe.lock().unwrap();
                p.apply_result = kResultFalse;
                p.fail_bus = activation_fails.then_some((kOutput as i32, 0));
            }
            let error = f.restore(vec![], vec![true]).unwrap_err().to_string();
            assert!(error.starts_with("Failed to restore component state (setState:"));
            if activation_fails {
                assert!(error.contains("; additionally failed to restore plugin lifecycle: VST3 interface error: activateBus failed"));
                f.assert_unready();
            } else {
                assert!(!error.contains("additionally"));
                assert!(f.plugin.is_active && f.plugin.is_processing);
                assert_eq!(
                    f.plugin
                        .process_data
                        .as_ref()
                        .unwrap()
                        .process_data
                        .numInputs,
                    0
                );
                assert!(
                    f.plugin.bus_activation.event_readiness.is_none(),
                    "failed apply does not grant checked readiness"
                );
            }
        }
    }

    #[test]
    fn audio_setup_pending_input_precedes_hot_and_cold_guards_without_mutation() {
        for hot in [false, true] {
            for com_points in [false, true] {
                let mut f = Fixture::new(vec![true], vec![true]);
                if hot {
                    f.plugin.start_processing().unwrap();
                }
                if com_points {
                    let changes = &f.plugin.process_data.as_ref().unwrap().input_param_changes;
                    let mut index = -1;
                    // SAFETY: the same retained COM queue owns the SDK input point.
                    let queue = unsafe { changes.addParameterData(&7, &mut index) };
                    let queue = unsafe { ComRef::<IParamValueQueue>::from_raw(queue) }.unwrap();
                    assert_eq!(unsafe { queue.addPoint(0, 0.5, &mut index) }, kResultOk);
                } else {
                    f.plugin.pending_param_changes.push(ParameterChange {
                        id: 7,
                        value: 0.5,
                        sample_offset: 0,
                    });
                }
                let snapshot = |f: &Fixture| {
                    let p = f.probe.lock().unwrap();
                    (
                        f.plugin.is_active,
                        f.plugin.is_processing,
                        f.plugin.applied_setup,
                        f.plugin.bus_activation.event_readiness,
                        &**f.plugin.process_data.as_ref().unwrap() as *const HostProcessData,
                        p.setups,
                        p.bus_calls.clone(),
                        p.dsp_calls,
                    )
                };
                let before = snapshot(&f);
                assert!(matches!(
                    f.plugin.setup_processing(),
                    Err(Error::PendingParameterDelivery)
                ));
                assert_eq!(snapshot(&f), before);
                assert!(f.plugin.pending_processor_parameter_input().unwrap());
                if com_points {
                    assert!(f.plugin.pending_param_changes.is_empty());
                    let changes = &f.plugin.process_data.as_ref().unwrap().input_param_changes;
                    let queue = unsafe { changes.getParameterData(0) };
                    let queue = unsafe { ComRef::<IParamValueQueue>::from_raw(queue) }.unwrap();
                    assert_eq!(unsafe { queue.getPointCount() }, 1);
                    let (mut offset, mut value) = (-1, -1.0);
                    assert_eq!(
                        unsafe { queue.getPoint(0, &mut offset, &mut value) },
                        kResultOk
                    );
                    assert_eq!((offset, value.to_bits()), (0, 0.5_f64.to_bits()));
                } else {
                    assert_eq!(f.plugin.pending_param_changes.len(), 1);
                    let value = &f.plugin.pending_param_changes[0];
                    assert_eq!(
                        (value.id, value.sample_offset, value.value.to_bits()),
                        (7, 0, 0.5_f64.to_bits())
                    );
                }
            }
        }
    }

    #[test]
    fn audio_setup_requires_an_inactive_stopped_component() {
        let mut f = Fixture::new(vec![true], vec![true]);
        f.plugin.activate().unwrap();
        f.probe.lock().unwrap().bus_calls.clear();
        assert!(f.plugin.setup_processing().is_err());
        assert!(f.plugin.applied_setup.is_some());
        assert!(f.probe.lock().unwrap().bus_calls.is_empty());
        f.plugin.start_processing().unwrap();
        assert!(f.plugin.setup_processing().is_err());
        assert!(f.plugin.is_active && f.plugin.is_processing);
        assert!(f.probe.lock().unwrap().bus_calls.is_empty());
    }

    #[test]
    fn local_restart_witness_uses_existing_native_object_identity_and_service_lineage() {
        use crate::plugin::{RestartSourceError as Failure, RestartSourceSettlement as Settlement};
        let mut a = Fixture::new(vec![true], vec![true]);
        let mut b = Fixture::new(vec![true], vec![true]);
        for fixture in [&mut a, &mut b] {
            fixture.plugin.component_handler = Some(ComWrapper::new(ComponentHandler::new(
                Arc::new(Mutex::new(Vec::with_capacity(MAX_PENDING_PARAM_CHANGES))),
            )));
            unsafe {
                assert_eq!(
                    fixture
                        .plugin
                        .component_handler
                        .as_ref()
                        .unwrap()
                        .restartComponent(4),
                    kResultOk
                );
            }
        }
        let witness = a.plugin.capture_restart_source_witness().unwrap();
        assert_eq!(witness.owner(), a.plugin.native_editor_owner);
        let _ = a.plugin.take_editor_events().unwrap();
        let _ = b.plugin.take_editor_events().unwrap();
        let other = b.plugin.pending_restart_cohort();
        assert_eq!(
            b.plugin.settle_restart_source_prefix(witness),
            Err(Failure::Conflict)
        );
        assert_eq!(b.plugin.pending_restart_cohort(), other);
        assert_eq!(
            a.plugin.settle_restart_source_prefix(witness),
            Ok(Settlement::Retired)
        );
        let handler = a.plugin.component_handler.as_ref().unwrap();
        unsafe {
            assert_eq!(handler.restartComponent(8), kResultOk);
        }
        let before = handler.editor_event_source_status();
        let lineage = handler.capture_restart_source_witness(a.plugin.native_editor_owner);
        assert_eq!(lineage, Err(Failure::Conflict));
        assert_eq!(a.plugin.service_host_requests().unwrap().bits(), 8);
        let handler = a.plugin.component_handler.as_ref().unwrap();
        assert_eq!(handler.editor_event_source_status(), before);
        assert!(!handler.pending_restart_cohort().pending());
        unsafe {
            assert_eq!(handler.restartComponent(4), kResultOk);
        }
        let after = a.plugin.capture_restart_source_witness().unwrap();
        assert_eq!(after.retirement_lineage(), witness.retirement_lineage() + 2);
        assert_eq!(a.probe.lock().unwrap().dsp_calls, 0);
        assert_eq!(b.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn initial_process_mode_reaches_first_setup_without_eager_deferred_preparation() {
        use crate::host::PluginLoadPreparation::{Deferred, Eager};
        use crate::plugin::ProcessMode;
        for (mode, native_mode) in [
            (ProcessMode::Realtime, ProcessModes_::kRealtime as i32),
            (ProcessMode::Offline, ProcessModes_::kOffline as i32),
            (ProcessMode::Prefetch, ProcessModes_::kPrefetch as i32),
        ] {
            let mut f = Fixture::with_initial_mode(vec![true], vec![true], Deferred, None, mode);
            f.plugin.finish_load_preparation().unwrap();
            assert!(f.probe.lock().unwrap().setup_modes.is_empty());
            assert!(f.probe.lock().unwrap().lifecycle.is_empty());
            assert!(f.plugin.process_data.is_none());
            f.restore(vec![true], vec![true]).unwrap();
            assert!(f.probe.lock().unwrap().setup_modes.is_empty());
            assert_eq!(f.plugin.process_mode, mode);
            assert!(!f.plugin.is_active && !f.plugin.is_processing);
            f.plugin.set_process_mode(mode).unwrap();
            assert_eq!(f.probe.lock().unwrap().setup_modes, [native_mode]);
            assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
        }
        let f =
            Fixture::with_initial_mode(vec![true], vec![true], Eager, None, ProcessMode::default());
        assert_eq!(
            f.probe.lock().unwrap().setup_modes,
            [ProcessModes_::kRealtime as i32]
        );
    }

    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn initial_prefetch_mode_preserves_existing_capability_and_error_precedence() {
        use crate::host::PluginLoadPreparation::Deferred;
        use crate::plugin::ProcessMode;
        for support in [
            ePrefetchableSupport_::kIsNeverPrefetchable as u32,
            ePrefetchableSupport_::kIsNotYetPrefetchable as u32,
        ] {
            let mut f = Fixture::with_initial_mode(
                vec![true],
                vec![true],
                Deferred,
                None,
                ProcessMode::Prefetch,
            );
            f.plugin.prefetchable_support = Some(support);
            assert!(matches!(
                f.plugin.finish_load_preparation(),
                Err(Error::Other(message))
                    if message == "plugin currently reports that prefetch processing is unsupported"
            ));
            assert!(f.probe.lock().unwrap().lifecycle.is_empty());
            assert!(f.plugin.process_data.is_none());
            assert!(!f.plugin.is_active && !f.plugin.is_processing);
            f.plugin.process_mode = ProcessMode::Realtime;
            f.plugin.pending_param_changes.push(ParameterChange {
                id: 7,
                sample_offset: 0,
                value: 0.5,
            });
            assert!(matches!(
                f.plugin.set_process_mode(ProcessMode::Prefetch),
                Err(Error::PendingParameterDelivery)
            ));
            assert_eq!(f.plugin.process_mode, ProcessMode::Realtime);
            assert_eq!(f.plugin.pending_param_changes.len(), 1);
            assert!(f.probe.lock().unwrap().lifecycle.is_empty());
            f.plugin.pending_param_changes.clear();
            assert!(matches!(
                f.plugin.set_process_mode(ProcessMode::Prefetch),
                Err(Error::Other(message))
                    if message == "plugin currently reports that prefetch processing is unsupported"
            ));
            assert_eq!(f.plugin.process_mode, ProcessMode::Realtime);
            assert!(f.probe.lock().unwrap().lifecycle.is_empty());
        }
        let mut f = Fixture::new(vec![true], vec![true]);
        f.plugin.start_processing().unwrap();
        f.plugin.prefetchable_support = Some(ePrefetchableSupport_::kIsNeverPrefetchable as u32);
        let previous_mode = f.plugin.process_mode;
        let previous_setups = f.probe.lock().unwrap().setups;
        assert!(matches!(
            f.plugin.set_process_mode(ProcessMode::Prefetch),
            Err(Error::Other(message)) if message == "cannot set process mode while processing"
        ));
        assert_eq!(f.plugin.process_mode, previous_mode);
        assert_eq!(f.probe.lock().unwrap().setups, previous_setups);
    }

    #[test]
    fn deferred_processing_prepares_saved_shape_before_first_event_and_audio_ack() {
        use crate::audio::ProcessingResourceBounds;
        use crate::host::PluginLoadPreparation::Deferred;
        let bounds = ProcessingResourceBounds::new(1, 2, 4, 4).unwrap();
        let mut f = Fixture::with_preparation(vec![true], vec![true], Deferred, Some(bounds));
        {
            let mut probe = f.probe.lock().unwrap();
            probe.audio_channels = 4; // Default is outside the final saved-state bounds.
            probe.event_default_active = true;
        }
        let original = f.plugin.component.as_ptr();
        let initial =
            unsafe { PluginImpl::initial_load_buses(&f.plugin.component, Deferred, Some(bounds)) }
                .unwrap();
        assert!(
            initial.audio_inputs.is_empty()
                && initial.audio_outputs.is_empty()
                && initial.event_inputs.is_empty()
                && initial.event_outputs.is_empty()
        );
        f.plugin.finish_load_preparation().unwrap();
        assert!(f.probe.lock().unwrap().lifecycle.is_empty());
        assert!(f.probe.lock().unwrap().bus_calls.is_empty());
        assert!(f.plugin.process_data.is_none());
        assert_eq!(f.plugin.prepared_meter_channels(), Some(None));
        f.probe.lock().unwrap().restored_audio_channels = Some(2);
        f.restore(vec![true], vec![true]).unwrap();
        assert_eq!(f.plugin.component.as_ptr(), original);
        assert_eq!(f.probe.lock().unwrap().lifecycle, [("set_state", 0)]);
        assert_eq!(f.plugin.prepared_meter_channels(), Some(None));
        f.plugin.setup_processing().unwrap();
        assert_eq!(
            f.probe.lock().unwrap().lifecycle,
            [
                ("set_state", 0),
                ("setup", 4),
                ("event_ack", 1),
                ("audio_ack", 1),
                ("audio_ack", 1),
            ]
        );
        assert_eq!(
            f.plugin.bus_activation.event_inputs[0].channel_count, 16,
            "event channels do not inherit the audio channel cap"
        );
        assert!(f.plugin.bus_activation.event_inputs[0].active);
        assert_eq!(f.plugin.prepared_meter_channels(), Some(Some(2)));
        let event_owner = f.plugin.bus_activation.event_inputs.as_ptr();
        f.probe.lock().unwrap().lifecycle.clear();
        f.plugin.setup_processing().unwrap();
        assert_eq!(f.plugin.bus_activation.event_inputs.as_ptr(), event_owner);
        assert_eq!(
            f.probe.lock().unwrap().lifecycle,
            [("setup", 4), ("audio_ack", 1), ("audio_ack", 1)]
        );
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn deferred_processing_refuses_default_or_restored_excess_without_ready_meters() {
        use crate::audio::ProcessingResourceBounds;
        use crate::host::PluginLoadPreparation::Deferred;
        let bounds = ProcessingResourceBounds::new(1, 2, 4, 4).unwrap();
        for restore in [false, true] {
            let f = Fixture::with_preparation(vec![true], vec![true], Deferred, Some(bounds));
            if restore {
                f.probe.lock().unwrap().restored_audio_channels = Some(3);
            } else {
                f.probe.lock().unwrap().audio_channels = 3;
            }
            let probe = Arc::clone(&f.probe);
            let mut plugin = super::processing_resource_tests::wrap(f.plugin, bounds);
            let meter = plugin.audio_levels.lock().unwrap().channels.as_ptr();
            assert!(plugin.audio_levels.lock().unwrap().channels.is_empty());
            let state = encode_state_snapshot(&StateSnapshot {
                component: vec![1],
                controller: None,
            })
            .unwrap();
            if restore {
                plugin.load_state(&state).unwrap();
                assert_eq!(probe.lock().unwrap().setups, 0);
            }
            let declared = plugin.native_audio_bus_info().unwrap();
            assert_eq!(declared.inputs[0].channel_count, 3);
            let result = plugin.start_processing();
            assert!(matches!(
                result,
                Err(Error::ProcessingResources(
                    crate::error::ProcessingResourceError::ChannelCount
                ))
            ));
            let levels = plugin.audio_levels.lock().unwrap();
            assert!(levels.channels.is_empty());
            assert_eq!(levels.channels.as_ptr(), meter);
            drop(levels);
            assert!(!plugin.is_processing());
            assert_eq!(probe.lock().unwrap().dsp_calls, 0);
            assert_eq!(probe.lock().unwrap().setups, 1);
        }
    }
    #[test]
    fn deferred_processing_pending_input_precedes_geometry_and_preserves_owners() {
        let bounds = crate::audio::ProcessingResourceBounds::new(1, 2, 4, 4).unwrap();
        let mut f = Fixture::with_preparation(
            vec![true],
            vec![true],
            crate::host::PluginLoadPreparation::Deferred,
            Some(bounds),
        );
        f.plugin.block_size = 5;
        f.plugin.pending_param_changes.push(ParameterChange {
            id: 7,
            value: 0.5,
            sample_offset: 0,
        });
        let old = f.plugin.pending_param_changes.as_ptr();
        let (result, operations) =
            super::super::data_exchange::measure_host_allocator_operations_for_test(|| {
                f.plugin.setup_processing()
            });
        assert!(matches!(result, Err(Error::PendingParameterDelivery)));
        assert_eq!(operations, 0);
        assert_eq!(f.plugin.pending_param_changes.as_ptr(), old);
        assert_eq!(f.plugin.pending_param_changes.len(), 1);
        assert!(f.plugin.process_data.is_none());
        assert!(f.plugin.applied_setup.is_none());
        assert!(f.probe.lock().unwrap().lifecycle.is_empty());
    }
    #[test]
    fn processing_resource_bounds_check_geometry_before_buffer_reservations() {
        super::processing_resource_tests::geometry();
    }
    #[test]
    fn processing_resource_bounds_preserve_real_process_and_activation_overlap() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::processing_resource_tests::rebuild(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn processing_resource_bounds_apply_to_public_caller_buffers_and_cached_meters() {
        let f = Fixture::new(vec![true], vec![true]);
        super::processing_resource_tests::caller_and_meter(f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);

        let bounds = crate::audio::ProcessingResourceBounds::new(1, 2, 4, 4).unwrap();
        let mut f = Fixture::new(vec![true], vec![true]);
        f.plugin.processing_resource_bounds = Some(bounds);
        let mut plugin = super::processing_resource_tests::wrap(f.plugin, bounds);
        let meter_owner = {
            let levels = plugin.audio_levels.lock().unwrap();
            (levels.channels.as_ptr(), levels.channels.capacity())
        };
        // Each control rebuilds real cached ProcessData from this COM component.
        // Mono stays mono; only zero outputs use the legacy stereo fallback.
        for (channels, expected_meter_channels) in [(1, 1), (0, 2), (2, 2), (1, 1)] {
            f.probe.lock().unwrap().audio_channels = channels;
            plugin
                .set_process_mode(crate::plugin::ProcessMode::Offline)
                .unwrap();
            let levels = plugin.audio_levels.lock().unwrap();
            assert_eq!(levels.channels.len(), expected_meter_channels);
            assert_eq!(
                (levels.channels.as_ptr(), levels.channels.capacity()),
                meter_owner,
                "cached layout synchronization preserves the one admitted meter Vec"
            );
        }
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn bounded_audio_bus_observation_preserves_owned_three_stage_query_order() {
        let mut f = Fixture::new(vec![true, false], vec![true]);
        super::audio_bus_observation_tests::query_order(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn audio_bus_arrangement_status_failures_keep_owned_borrowed_error_order_and_frame_reuse() {
        let mut f = Fixture::new(vec![true, false], vec![true, false]);
        super::audio_bus_observation_tests::arrangement_status(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn bounded_audio_bus_observation_caps_each_actual_direction_before_iteration() {
        let mut f = Fixture::new(vec![true; 32], vec![true; 32]);
        super::audio_bus_observation_tests::bounds(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn bounded_audio_bus_observation_preserves_stage_errors_and_cached_ack_facts() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::audio_bus_observation_tests::errors_and_cached_facts(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn bounded_audio_bus_observation_is_control_owned_and_avoids_metadata_containers() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::audio_bus_observation_tests::owner_and_allocations(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn compatible_parameter_metadata_preserves_owned_query_and_skip_semantics() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::compatibility(&mut f.plugin);
    }
    #[test]
    fn compatible_parameter_metadata_bounds_actual_count_without_allocating_rows() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::bounds_and_allocations(&mut f.plugin);
    }
    #[test]
    fn parameter_input_refuses_without_changing_dsp_or_controller() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::input_refusals_and_boundary_acceptance(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn controller_owner_service_leaves_concurrent_mirrors_for_later_turns() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::owner_service_leaves_concurrent_mirrors_for_later_turns(
            &mut f.plugin,
        );
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn deferred_parameter_input_preserves_backpressure_and_fifo() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::deferred_input_backpressure_and_order(&mut f.plugin);
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn coherent_queries_refuse_replenished_controller_input() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::coherent_queries_refuse_replenished_controller_input(
            &mut f.plugin,
        );
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn capture_and_restore_preserve_pending_controller_input() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::capture_and_restore_preserve_pending_controller_input(
            &mut f.plugin,
        );
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn full_owner_pending_query_preserves_source_and_storage() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::parameter_metadata_tests::full_owner_pending_query_preserves_source_and_storage(
            &mut f.plugin,
        );
        assert_eq!(f.probe.lock().unwrap().dsp_calls, 0);
    }
    #[test]
    fn original_bounded_value_query_does_not_gain_presentation_calls_or_drain() {
        let mut f = Fixture::new(vec![true], vec![true]);
        super::controller_presentation_tests::assert_original_value_query_sequence(&mut f.plugin);
    }
}
