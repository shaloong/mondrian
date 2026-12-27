//! VST3 initial controller-value qualification fixture, adapted from the MIT/Apache-2.0
//! `vst3-rs` Gain example pinned by the Mondrian workspace.
#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr, CString};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::{ptr, slice};

use vst3::{uid, Class, ComPtr, ComRef, ComWrapper, Steinberg::Vst::*, Steinberg::*};

// The host can unload this cdylib before its caller thread exits. Record
// affinity without installing a thread-exit destructor in the fixture.
fn thread_token() -> u64 {
    thread_local! {
        static TOKEN: u64 = {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            NEXT.fetch_add(1, Ordering::Relaxed)
        };
    }
    TOKEN.with(|&token| token)
}

// The bindgen enum's signedness depends on the platform C++ ABI. VST3
// passes these enum values through fixed signed interface fields.
const MEDIA_AUDIO: MediaType = MediaTypes_::kAudio as MediaType;
const MEDIA_EVENT: MediaType = MediaTypes_::kEvent as MediaType;
const BUS_INPUT: BusDirection = BusDirections_::kInput as BusDirection;
const BUS_OUTPUT: BusDirection = BusDirections_::kOutput as BusDirection;
const SAMPLE_32: i32 = SymbolicSampleSizes_::kSample32 as i32;
const SAMPLE_64: i32 = SymbolicSampleSizes_::kSample64 as i32;

fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let c_string = CString::new(src).unwrap_or_else(|_| CString::default());
    let bytes = c_string.as_bytes_with_nul();

    for (src, dst) in bytes.iter().zip(dst.iter_mut()) {
        *dst = *src as c_char;
    }

    if bytes.len() > dst.len() {
        if let Some(last) = dst.last_mut() {
            *last = 0;
        }
    }
}

fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let mut len = 0;
    for (src, dst) in src.encode_utf16().zip(dst.iter_mut()) {
        *dst = src as TChar;
        len += 1;
    }

    if len < dst.len() {
        dst[len] = 0;
    } else if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

unsafe fn len_wstring(string: *const TChar) -> usize {
    let mut len = 0;

    while *string.offset(len) != 0 {
        len += 1;
    }

    len as usize
}

const PLUGIN_NAME: &str = "Mondrian Initial Values Fixture";
const STATE_MAGIC: [u8; 4] = *b"MIV1";
const STATE_VERSION: u32 = 1;

unsafe fn read_gain_state(stream: *mut IBStream) -> Option<(f64, u32)> {
    let stream = ComRef::from_raw(stream)?;
    let mut bytes = [0_u8; 20];
    let mut read = 0_i32;
    if stream.read(
        bytes.as_mut_ptr().cast::<c_void>(),
        bytes.len() as i32,
        &mut read,
    ) != kResultOk
        || read as usize != bytes.len()
        || bytes[..4] != STATE_MAGIC
        || u32::from_le_bytes(bytes[4..8].try_into().ok()?) != STATE_VERSION
    {
        return None;
    }
    let gain = f64::from_le_bytes(bytes[8..16].try_into().ok()?);
    let mode = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    (gain.is_finite() && (0.0..=1.0).contains(&gain) && mode <= 20).then_some((gain, mode))
}

unsafe fn write_gain_state(stream: *mut IBStream, gain: f64, mode: u32) -> tresult {
    let Some(stream) = ComRef::from_raw(stream) else {
        return kInvalidArgument;
    };
    let mut bytes = [0_u8; 20];
    bytes[..4].copy_from_slice(&STATE_MAGIC);
    bytes[4..8].copy_from_slice(&STATE_VERSION.to_le_bytes());
    bytes[8..16].copy_from_slice(&gain.to_le_bytes());
    bytes[16..20].copy_from_slice(&mode.to_le_bytes());
    let mut written = 0_i32;
    if stream.write(
        bytes.as_mut_ptr().cast::<c_void>(),
        bytes.len() as i32,
        &mut written,
    ) == kResultOk
        && written as usize == bytes.len()
    {
        kResultOk
    } else {
        kResultFalse
    }
}

unsafe fn write_audit(stream: *mut IBStream, bytes: &[u8]) -> tresult {
    let Some(stream) = ComRef::from_raw(stream) else {
        return kInvalidArgument;
    };
    let mut written = 0;
    if stream.write(
        bytes.as_ptr().cast_mut().cast(),
        bytes.len() as i32,
        &mut written,
    ) == kResultOk
        && written as usize == bytes.len()
    {
        kResultOk
    } else {
        kResultFalse
    }
}

// Selected only by a dedicated SDK test process. Absent this opt-in, all old
// modes retain their original stereo/event-free declarations and state bytes.
struct DeferredLayoutAudit {
    enabled: bool,
    instance: u64,
    restored: AtomicBool,
    setup_calls: AtomicU32,
    first_frames: AtomicU32,
    first_rate: AtomicU64,
    audio_acks: AtomicU32,
    event_acks: AtomicU32,
    arrangement_acks: AtomicU32,
    component_active: AtomicBool,
    violations: AtomicU32,
    signal_calls: AtomicU32,
}

impl DeferredLayoutAudit {
    fn new() -> Self {
        static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
        let enabled = std::env::var_os("MONDRIAN_VST3_INITIAL_VALUES_DEFERRED_LAYOUT")
            .is_some_and(|value| value == "1");
        Self {
            enabled,
            instance: if enabled {
                NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed)
            } else {
                0
            },
            restored: AtomicBool::new(false),
            setup_calls: AtomicU32::new(0),
            first_frames: AtomicU32::new(0),
            first_rate: AtomicU64::new(0),
            audio_acks: AtomicU32::new(0),
            event_acks: AtomicU32::new(0),
            arrangement_acks: AtomicU32::new(0),
            component_active: AtomicBool::new(false),
            violations: AtomicU32::new(0),
            signal_calls: AtomicU32::new(0),
        }
    }

    fn audio_channels(&self) -> i32 {
        if self.enabled && !self.restored.load(Ordering::Relaxed) {
            6
        } else {
            2
        }
    }

    fn reject(&self, reason: u32) -> tresult {
        self.violations.fetch_or(reason, Ordering::Relaxed);
        kResultFalse
    }

    fn bytes(&self) -> [u8; 64] {
        let mut bytes = [0; 64];
        bytes[..4].copy_from_slice(b"MDF1");
        bytes[4..8].copy_from_slice(&1_u32.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.instance.to_le_bytes());
        bytes[16..20]
            .copy_from_slice(&u32::from(self.restored.load(Ordering::Relaxed)).to_le_bytes());
        bytes[20..24].copy_from_slice(&self.audio_channels().to_le_bytes());
        bytes[24..28].copy_from_slice(&self.setup_calls.load(Ordering::Relaxed).to_le_bytes());
        bytes[28..32].copy_from_slice(&self.first_frames.load(Ordering::Relaxed).to_le_bytes());
        bytes[32..40].copy_from_slice(&self.first_rate.load(Ordering::Relaxed).to_le_bytes());
        bytes[40..44].copy_from_slice(&self.audio_acks.load(Ordering::Relaxed).to_le_bytes());
        bytes[44..48].copy_from_slice(&self.event_acks.load(Ordering::Relaxed).to_le_bytes());
        bytes[48..52].copy_from_slice(&self.arrangement_acks.load(Ordering::Relaxed).to_le_bytes());
        bytes[52..56].copy_from_slice(
            &u32::from(self.component_active.load(Ordering::Relaxed)).to_le_bytes(),
        );
        bytes[56..60].copy_from_slice(&self.violations.load(Ordering::Relaxed).to_le_bytes());
        bytes[60..64].copy_from_slice(&self.signal_calls.load(Ordering::Relaxed).to_le_bytes());
        bytes
    }
}

struct GainProcessor {
    mode: AtomicU32,
    deferred: DeferredLayoutAudit,
    active_buses: AtomicU32,
    process_calls: AtomicUsize,
    host: RefCell<Option<ComPtr<IHostApplication>>>,
    connection: RefCell<Option<ComPtr<IConnectionPoint>>>,
    control_thread: Cell<Option<u64>>,
    gain: AtomicU64,
    sample_rate: AtomicU64,
}

impl Class for GainProcessor {
    type Interfaces = (
        IComponent,
        IAudioProcessor,
        IProcessContextRequirements,
        IConnectionPoint,
    );
}

impl GainProcessor {
    const CID: TUID = uid(0x61921CF4, 0x3A2B4A68, 0xAE5AE082, 0x41D85E22);

    fn new() -> GainProcessor {
        GainProcessor {
            gain: AtomicU64::new(0.5f64.to_bits()),
            sample_rate: AtomicU64::new(0),
            mode: AtomicU32::new(0),
            deferred: DeferredLayoutAudit::new(),
            active_buses: AtomicU32::new(0),
            process_calls: AtomicUsize::new(0),
            host: RefCell::new(None),

            connection: RefCell::new(None),
            control_thread: Cell::new(None),
        }
    }
}

impl IPluginBaseTrait for GainProcessor {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        let Some(host) =
            ComRef::from_raw(_context).and_then(|host| host.cast::<IHostApplication>())
        else {
            return kInvalidArgument;
        };
        *self.host.borrow_mut() = Some(host);
        self.control_thread.set(Some(thread_token()));
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        self.connection.borrow_mut().take();
        self.control_thread.set(None);
        kResultOk
    }
}

impl IConnectionPointTrait for GainProcessor {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            return kInvalidArgument;
        }
        let Some(other) = ComRef::from_raw(other) else {
            return kInvalidArgument;
        };
        let mut connection = self.connection.borrow_mut();
        if connection.is_some() {
            return kResultFalse;
        }
        *connection = Some(other.to_com_ptr());
        kResultOk
    }

    unsafe fn disconnect(&self, other: *mut IConnectionPoint) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            return kInvalidArgument;
        }
        let mut connection = self.connection.borrow_mut();
        if !connection.as_ref().is_some_and(|peer| peer.as_ptr() == other) {
            return kInvalidArgument;
        }
        connection.take();
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        kResultFalse
    }
}

impl IComponentTrait for GainProcessor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        *class_id = GainController::CID;
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, mediaType: MediaType, dir: BusDirection) -> i32 {
        if mediaType == MEDIA_AUDIO
            && matches!(dir, BUS_INPUT | BUS_OUTPUT)
        {
            1
        } else if self.deferred.enabled
            && mediaType == MEDIA_EVENT
            && dir == BUS_INPUT
        {
            1
        } else {
            0
        }
    }

    unsafe fn getBusInfo(
        &self,
        media_type: MediaType,
        direction: BusDirection,
        index: i32,
        output: *mut BusInfo,
    ) -> tresult {
        if output.is_null() || index != 0 || self.getBusCount(media_type, direction) != 1 {
            return kInvalidArgument;
        }
        let bus = &mut *output;
        bus.mediaType = media_type;
        bus.direction = direction;
        bus.channelCount = if media_type == MEDIA_EVENT {
            16
        } else {
            self.deferred.audio_channels()
        };
        copy_wstring("Main", &mut bus.name);
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }

    unsafe fn getRoutingInfo(
        &self,
        _in_info: *mut RoutingInfo,
        _out_info: *mut RoutingInfo,
    ) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(
        &self,
        media_type: MediaType,
        direction: BusDirection,
        index: i32,
        state: TBool,
    ) -> tresult {
        if index < 0 || index >= self.getBusCount(media_type, direction) {
            return kInvalidArgument;
        }
        if self.deferred.enabled {
            if self.deferred.setup_calls.load(Ordering::Relaxed) == 0
                || self.deferred.violations.load(Ordering::Relaxed) != 0
            {
                return self.deferred.reject(4);
            }
            if media_type == MEDIA_EVENT {
                self.deferred.event_acks.fetch_add(1, Ordering::Relaxed);
                return kResultOk;
            }
            self.deferred.audio_acks.fetch_add(1, Ordering::Relaxed);
        }
        let bit = 1
            << (index
                + if direction == BUS_OUTPUT {
                    8
                } else {
                    0
                });
        if state != 0 {
            self.active_buses.fetch_or(bit, Ordering::Relaxed);
        } else {
            self.active_buses.fetch_and(!bit, Ordering::Relaxed);
        }
        kResultOk
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        if self.deferred.enabled {
            if state != 0
                && (self.deferred.setup_calls.load(Ordering::Relaxed) == 0
                    || !self.deferred.restored.load(Ordering::Relaxed)
                    || self.deferred.violations.load(Ordering::Relaxed) != 0)
            {
                return self.deferred.reject(8);
            }
            self.deferred.component_active.store(state != 0, Ordering::Relaxed);
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let Some((gain, mode)) = read_gain_state(state) else {
            return kResultFalse;
        };
        if self.deferred.enabled {
            if mode != 15 {
                return kResultFalse;
            }
            self.deferred.restored.store(true, Ordering::Relaxed);
        } else if mode == 15 {
            return kResultFalse;
        }
        self.gain.store(gain.to_bits(), Ordering::Release);
        self.mode.store(mode, Ordering::Release);
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let result = write_gain_state(
            state,
            f64::from_bits(self.gain.load(Ordering::Acquire)),
            self.mode.load(Ordering::Acquire),
        );
        if result != kResultOk {
            return result;
        }
        let result = write_audit(
            state,
            &(self.process_calls.load(Ordering::Relaxed) as u32).to_le_bytes(),
        );
        if result != kResultOk || !self.deferred.enabled {
            return result;
        }
        write_audit(state, &self.deferred.bytes())
    }
}

impl IAudioProcessorTrait for GainProcessor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: i32,
        outputs: *mut SpeakerArrangement,
        num_outs: i32,
    ) -> tresult {
        if self.deferred.enabled {
            if !self.deferred.restored.load(Ordering::Relaxed)
                || self.deferred.violations.load(Ordering::Relaxed) != 0
            {
                return self.deferred.reject(16);
            }
            self.deferred.arrangement_acks.fetch_add(1, Ordering::Relaxed);
        }
        let count = self.getBusCount(MEDIA_AUDIO, BUS_INPUT);
        if num_ins != count || num_outs != 1 || inputs.is_null() || outputs.is_null() {
            return kResultFalse;
        }
        if slice::from_raw_parts(inputs, count as usize)
            .iter()
            .any(|value| *value != SpeakerArr::kStereo)
            || *outputs != SpeakerArr::kStereo
        {
            return kResultFalse;
        }

        kResultTrue
    }

    unsafe fn getBusArrangement(
        &self,
        dir: BusDirection,
        index: i32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        match dir {
            BUS_INPUT => {
                if index >= 0 && index < self.getBusCount(MEDIA_AUDIO, dir) {
                    *arr = if self.deferred.audio_channels() == 6 {
                        SpeakerArr::k51
                    } else {
                        SpeakerArr::kStereo
                    };
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            BUS_OUTPUT => {
                if index == 0 {
                    *arr = if self.deferred.audio_channels() == 6 {
                        SpeakerArr::k51
                    } else {
                        SpeakerArr::kStereo
                    };
                    kResultOk
                } else {
                    kInvalidArgument
                }
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn canProcessSampleSize(&self, symbolic_sample_size: i32) -> tresult {
        match symbolic_sample_size {
            SAMPLE_32 => kResultOk,
            SAMPLE_64 => kNotImplemented,
            _ => kInvalidArgument,
        }
    }

    unsafe fn getLatencySamples(&self) -> u32 {
        0
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        if setup.is_null() {
            return kInvalidArgument;
        }
        let rate = (*setup).sampleRate;
        if self.deferred.enabled {
            if self.deferred.setup_calls.fetch_add(1, Ordering::Relaxed) == 0 {
                self.deferred.first_rate.store(rate.to_bits(), Ordering::Relaxed);
                self.deferred
                    .first_frames
                    .store((*setup).maxSamplesPerBlock as u32, Ordering::Relaxed);
            }
            if !self.deferred.restored.load(Ordering::Relaxed) {
                return self.deferred.reject(1);
            }
            if rate != 48_000.0
                || (*setup).maxSamplesPerBlock != 4
                || (*setup).processMode != ProcessModes_::kOffline as i32
            {
                return self.deferred.reject(2);
            }
            if self.deferred.violations.load(Ordering::Relaxed) != 0 {
                return kResultFalse;
            }
        }
        if !rate.is_finite() || rate <= 0.0 {
            return kInvalidArgument;
        }
        self.sample_rate.store(rate.to_bits(), Ordering::Relaxed);
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        if _state == 0 {
            return kResultOk;
        }
        if self.control_thread.get() != Some(thread_token()) {
            return kInvalidArgument;
        }
        let Some(host) = self.host.borrow().clone() else {
            return kResultFalse;
        };
        let Some(peer) = self.connection.borrow().clone() else {
            return kResultFalse;
        };
        let mut cid = IMessage_iid;
        let mut iid = IMessage_iid;
        let mut raw = ptr::null_mut();
        if host.createInstance(&mut cid, &mut iid, &mut raw) != kResultOk {
            return kResultFalse;
        }
        let Some(message) = ComPtr::<IMessage>::from_raw(raw.cast()) else {
            return kResultFalse;
        };
        message.setMessageID(c"mondrian.fixture.initial-value-arm".as_ptr());
        peer.notify(message.as_ptr())
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        let data = &*data;
        if self.deferred.enabled
            && (!self.deferred.restored.load(Ordering::Relaxed)
                || self.deferred.setup_calls.load(Ordering::Relaxed) == 0
                || !self.deferred.component_active.load(Ordering::Relaxed)
                || self.deferred.violations.load(Ordering::Relaxed) != 0)
        {
            return self.deferred.reject(32);
        }
        if data.numSamples == 0 {
            // A real parameter-only Process may omit audio buses entirely.
            // Keep the old one-bus form legal too; never dereference PCM here.
            if data.symbolicSampleSize != SAMPLE_32
                || !matches!(data.numInputs, 0 | 1)
                || !matches!(data.numOutputs, 0 | 1)
            {
                return kInvalidArgument;
            }
            let mut gain = f64::from_bits(self.gain.load(Ordering::Relaxed));
            if let Some(changes) = ComRef::from_raw(data.inputParameterChanges) {
                let queues = changes.getParameterCount();
                if !(0..=1024).contains(&queues) {
                    return kInvalidArgument;
                }
                for index in 0..queues {
                    let Some(queue) = ComRef::from_raw(changes.getParameterData(index)) else {
                        return kInvalidArgument;
                    };
                    let points = queue.getPointCount();
                    if queue.getParameterId() != 0 || !(0..=4096).contains(&points) {
                        return kInvalidArgument;
                    }
                    for point in 0..points {
                        let mut offset = 0;
                        let mut value = 0.0;
                        if queue.getPoint(point, &mut offset, &mut value) != kResultOk
                            || offset != 0
                            || !value.is_finite()
                            || !(0.0..=1.0).contains(&value)
                        {
                            return kInvalidArgument;
                        }
                        gain = value;
                    }
                }
            }
            self.gain.store(gain.to_bits(), Ordering::Relaxed);
            self.process_calls.fetch_add(1, Ordering::Relaxed);
            return kResultOk;
        }
        if data.numSamples < 0
            || data.numInputs != 1
            || data.numOutputs != 1
            || data.symbolicSampleSize != SAMPLE_32
            || data.inputs.is_null()
            || data.outputs.is_null()
        {
            return kInvalidArgument;
        }
        if self.deferred.enabled && data.numSamples != 4 {
            return self.deferred.reject(32);
        }
        let input = &*data.inputs;
        let output = &*data.outputs;
        if input.numChannels != 2
            || output.numChannels != 2
            || input.__field0.channelBuffers32.is_null()
            || output.__field0.channelBuffers32.is_null()
            || self.active_buses.load(Ordering::Relaxed) != 257
        {
            return kInvalidArgument;
        }
        let mut gain = f64::from_bits(self.gain.load(Ordering::Relaxed));
        let changes = ComRef::from_raw(data.inputParameterChanges);
        let queue = changes.and_then(|changes| {
            (0..changes.getParameterCount()).find_map(|index| {
                ComRef::from_raw(changes.getParameterData(index))
                    .filter(|queue| queue.getParameterId() == 0)
            })
        });
        let mut point = 0;
        for frame in 0..data.numSamples {
            if let Some(queue) = &queue {
                while point < queue.getPointCount() {
                    let mut offset = 0;
                    let mut value = 0.0;
                    if queue.getPoint(point, &mut offset, &mut value) != kResultOk
                        || offset < frame
                        || offset >= data.numSamples
                        || !value.is_finite()
                        || !(0.0..=1.0).contains(&value)
                    {
                        return kInvalidArgument;
                    }
                    if offset != frame {
                        break;
                    }
                    gain = value;
                    point += 1;
                }
            }
            for channel in 0..2 {
                let source = *input.__field0.channelBuffers32.add(channel);
                let destination = *output.__field0.channelBuffers32.add(channel);
                if source.is_null() || destination.is_null() {
                    return kInvalidArgument;
                }
                *destination.add(frame as usize) = *source.add(frame as usize) * gain as f32;
            }
        }
        self.gain.store(gain.to_bits(), Ordering::Relaxed);
        self.process_calls.fetch_add(1, Ordering::Relaxed);
        if self.deferred.enabled {
            self.deferred.signal_calls.fetch_add(1, Ordering::Relaxed);
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> u32 {
        0
    }
}

impl IProcessContextRequirementsTrait for GainProcessor {
    unsafe fn getProcessContextRequirements(&self) -> u32 {
        0
    }
}

struct GainController {
    armed: Cell<bool>,
    // Modes16–20 change their metadata only at the real armed setter, never
    // merely because setProcessing armed the controller or a getter ran.
    late_info_changed: Cell<bool>,
    mode14_edit_result: Cell<Option<tresult>>,
    metadata_reads: Cell<u32>,
    value_reads: Cell<u32>,
    setters: Cell<u32>,
    last_observed: Cell<f64>,
    wrong_thread: Cell<bool>,
    mode: Cell<u32>,
    gain: Cell<f64>,
    handler: RefCell<Option<ComPtr<IComponentHandler>>>,
    host: RefCell<Option<ComPtr<IHostApplication>>>,
    connection: RefCell<Option<ComPtr<IConnectionPoint>>>,
    control_thread: Cell<Option<u64>>,
}

impl Class for GainController {
    type Interfaces = (IEditController, IConnectionPoint);
}

thread_local! {
    static EDIT_STIMULUS: Cell<*mut IComponentHandler> = const { Cell::new(ptr::null_mut()) };
}

/// Deliver one independent edit on the fixture's actual controller thread.
#[no_mangle]
pub extern "C" fn MondrianFixtureEmitEditorEdit() -> tresult {
    EDIT_STIMULUS
        .try_with(|source| {
            // SAFETY: replace_handler clears this thread's non-owning slot
            // before releasing its COM reference. Hold a reference across calls.
            let Some(handler) = (unsafe { ComRef::from_raw(source.get()) }) else {
                return kResultFalse;
            };
            let handler = handler.to_com_ptr();
            unsafe {
                let begin = handler.beginEdit(0);
                if begin != kResultOk {
                    return begin;
                }
                let edit = handler.performEdit(0, 0.875);
                let end = handler.endEdit(0);
                if edit != kResultOk {
                    edit
                } else {
                    end
                }
            }
        })
        .unwrap_or(kResultFalse)
}

impl Drop for GainController {
    fn drop(&mut self) {
        self.replace_handler(None);
    }
}

impl GainController {
    const CID: TUID = uid(0xEC17903F, 0xF1DF4C58, 0x916B130B, 0xF5711940);

    fn replace_handler(&self, handler: Option<ComPtr<IComponentHandler>>) {
        let previous = self.handler.replace(handler);
        let current = self.handler.borrow();
        let _ = EDIT_STIMULUS.try_with(|source| {
            if let Some(handler) = current.as_ref() {
                source.set(handler.as_ptr());
            } else if previous.as_ref().is_some_and(|handler| handler.as_ptr() == source.get()) {
                source.set(ptr::null_mut());
            }
        });
    }

    fn new() -> GainController {
        GainController {
            armed: Cell::new(false),
            late_info_changed: Cell::new(false),
            mode14_edit_result: Cell::new(None),
            metadata_reads: Cell::new(0),
            value_reads: Cell::new(0),
            setters: Cell::new(0),
            last_observed: Cell::new(0.0),
            wrong_thread: Cell::new(false),
            gain: Cell::new(0.5),
            mode: Cell::new(0),
            handler: RefCell::new(None),
            host: RefCell::new(None),
            connection: RefCell::new(None),
            control_thread: Cell::new(None),
        }
    }

    unsafe fn restore_mode14_value(&self) -> tresult {
        // Both controller restore entry points run for one host load. Notify
        // only once per controller instance, retaining the actual callback
        // result. This never updates the separate component's DSP gain.
        self.gain.set(0.75);
        if let Some(result) = self.mode14_edit_result.get() {
            return result;
        }
        let Some(handler) = self.handler.borrow().clone() else {
            return kResultFalse;
        };
        // Reentrant restore during the callback fails closed without a
        // second notification; even a failed actual attempt is not replayed.
        self.mode14_edit_result.set(Some(kResultFalse));
        let result = handler.performEdit(0, 0.75);
        self.mode14_edit_result.set(Some(result));
        result
    }
}

impl IPluginBaseTrait for GainController {
    unsafe fn initialize(&self, context: *mut FUnknown) -> tresult {
        let Some(host) = ComRef::from_raw(context).and_then(|host| host.cast::<IHostApplication>())
        else {
            return kInvalidArgument;
        };
        *self.host.borrow_mut() = Some(host);
        self.control_thread.set(Some(thread_token()));
        kResultOk
    }

    unsafe fn terminate(&self) -> tresult {
        self.connection.borrow_mut().take();
        self.replace_handler(None);
        self.host.borrow_mut().take();
        self.control_thread.set(None);
        kResultOk
    }
}

impl IConnectionPointTrait for GainController {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            return kInvalidArgument;
        }
        let Some(other) = ComRef::from_raw(other) else {
            return kInvalidArgument;
        };
        let mut connection = self.connection.borrow_mut();
        if connection.is_some() {
            return kResultFalse;
        }
        *connection = Some(other.to_com_ptr());
        kResultOk
    }

    unsafe fn disconnect(&self, other: *mut IConnectionPoint) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            return kInvalidArgument;
        }
        let mut connection = self.connection.borrow_mut();
        if !connection.as_ref().is_some_and(|peer| peer.as_ptr() == other) {
            return kInvalidArgument;
        }
        connection.take();
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        let Some(message) = ComRef::from_raw(_message) else {
            return kInvalidArgument;
        };
        let id = message.getMessageID();
        if id.is_null() || CStr::from_ptr(id).to_bytes() != b"mondrian.fixture.initial-value-arm" {
            return kResultFalse;
        }
        self.armed.set(true);
        kResultOk
    }
}

impl IEditControllerTrait for GainController {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        let Some((gain, mode)) = read_gain_state(state) else {
            return kResultFalse;
        };
        self.late_info_changed.set(false);
        if matches!(mode, 14 | 15) {
            self.mode.set(mode);
            return self.restore_mode14_value();
        }
        self.gain.set(gain);
        self.mode.set(mode);
        if mode != 0 {
            let Some(handler) = self.handler.borrow().clone() else {
                return kResultFalse;
            };
            let flags = match mode {
                2 => 12,
                3 => 16,
                _ => 4,
            };
            return handler.restartComponent(flags);
        }
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        let Some((gain, mode)) = read_gain_state(state) else {
            return kResultFalse;
        };
        self.late_info_changed.set(false);
        if matches!(mode, 14 | 15) {
            self.mode.set(mode);
            return self.restore_mode14_value();
        }
        self.gain.set(gain);
        self.mode.set(mode);
        if mode != 0 {
            let Some(handler) = self.handler.borrow().clone() else {
                return kResultFalse;
            };
            let flags = match mode {
                2 => 12,
                3 => 16,
                _ => 4,
            };
            return handler.restartComponent(flags);
        }
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        let result = write_gain_state(state, self.gain.get(), self.mode.get());
        if result != kResultOk {
            return result;
        }
        let mut audit = [0_u8; 24];
        audit[..4].copy_from_slice(&self.metadata_reads.get().to_le_bytes());
        audit[4..8].copy_from_slice(&self.value_reads.get().to_le_bytes());
        audit[8..12].copy_from_slice(&self.setters.get().to_le_bytes());
        audit[12..20].copy_from_slice(&self.last_observed.get().to_le_bytes());
        audit[20..24].copy_from_slice(&u32::from(self.wrong_thread.get()).to_le_bytes());
        write_audit(state, &audit)
    }

    unsafe fn getParameterCount(&self) -> i32 {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return -1;
        }
        if self.armed.get() && self.mode.get() == 10 {
            1025
        } else if self.armed.get() && self.mode.get() == 11 {
            -1
        } else if self.armed.get() && self.mode.get() == 12 {
            0
        } else {
            1
        }
    }

    unsafe fn getParameterInfo(&self, param_index: i32, info: *mut ParameterInfo) -> tresult {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        self.metadata_reads.set(self.metadata_reads.get() + 1);
        if param_index != 0 || info.is_null() || (self.armed.get() && self.mode.get() == 8) {
            return kInvalidArgument;
        }
        let info = &mut *info;
        info.id = if self.armed.get() && self.mode.get() == 7 {
            99
        } else {
            0
        };
        copy_wstring("Gain", &mut info.title);
        copy_wstring("Gain", &mut info.shortTitle);
        copy_wstring("", &mut info.units);
        info.stepCount = 0;
        info.defaultNormalizedValue = 0.5;
        info.unitId = 0;
        info.flags = ParameterInfo_::ParameterFlags_::kCanAutomate;
        if self.late_info_changed.get() {
            match self.mode.get() {
                17 => info.defaultNormalizedValue = 0.625,
                18 => info.stepCount = 4,
                19 => info.flags = ParameterInfo_::ParameterFlags_::kNoFlags,
                20 => copy_wstring("Gain Updated", &mut info.title),
                _ => {} // Mode16 deliberately leaves the admitted projection unchanged.
            }
        }
        kResultOk
    }

    unsafe fn getParamStringByValue(
        &self,
        id: u32,
        value_normalized: f64,
        string: *mut String128,
    ) -> tresult {
        let slice = unsafe { &mut *string };

        match id {
            0 => {
                let display = value_normalized.to_string();
                copy_wstring(&display, slice);
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn getParamValueByString(
        &self,
        id: u32,
        string: *mut TChar,
        value_normalized: *mut f64,
    ) -> tresult {
        match id {
            0 => {
                let len = len_wstring(string as *const TChar);
                if let Ok(string) =
                    String::from_utf16(slice::from_raw_parts(string as *const u16, len))
                {
                    if let Ok(value) = f64::from_str(&string) {
                        *value_normalized = value;
                        return kResultOk;
                    }
                }
                kInvalidArgument
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: u32, value_normalized: f64) -> f64 {
        match id {
            0 => value_normalized,
            _ => 0.0,
        }
    }

    unsafe fn plainParamToNormalized(&self, id: u32, plain_value: f64) -> f64 {
        match id {
            0 => plain_value,
            _ => 0.0,
        }
    }

    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return f64::NAN;
        }
        self.value_reads.set(self.value_reads.get() + 1);
        if self.armed.get() {
            if let Some(handler) = self.handler.borrow().clone() {
                if self.mode.get() == 6 {
                    handler.restartComponent(4);
                }
                if self.mode.get() == 9 {
                    handler.beginEdit(0);
                    handler.performEdit(0, 0.875);
                    handler.endEdit(0);
                }
            }
        }
        let value = match (self.armed.get(), self.mode.get(), id) {
            (true, 4, _) => f64::NAN,
            (true, 5, _) => 1.25,
            (_, _, 0) => self.gain.get(),
            _ => 0.0,
        };
        self.last_observed.set(value);
        value
    }

    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        self.setters.set(self.setters.get() + 1);
        if self.control_thread.get() != Some(thread_token()) {
            self.wrong_thread.set(true);
            return kInvalidArgument;
        }
        if id != 0 || !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return kInvalidArgument;
        }
        self.gain.set(value);
        if self.armed.get() && matches!(self.mode.get(), 13 | 16..=20) {
            let Some(handler) = self.handler.borrow().clone() else {
                return kResultFalse;
            };
            // A real control-thread setter reached by deferred mirror service.
            // Preserve the callback's actual status; do not synthesize an Ack.
            let flags = if self.mode.get() == 13 {
                4
            } else {
                self.late_info_changed.set(true);
                16
            };
            return handler.restartComponent(flags);
        }
        kResultOk
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        if self.control_thread.get().is_some_and(|owner| owner != thread_token()) {
            return kInvalidArgument;
        }
        self.replace_handler(ComRef::from_raw(handler).map(|handler| handler.to_com_ptr()));
        kResultOk
    }

    unsafe fn createView(&self, _name: *const c_char) -> *mut IPlugView {
        ptr::null_mut()
    }
}

struct Factory {}

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        let info = &mut *info;

        copy_cstring("Vendor", &mut info.vendor);
        copy_cstring("https://example.com", &mut info.url);
        copy_cstring("someone@example.com", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;

        kResultOk
    }

    unsafe fn countClasses(&self) -> i32 {
        2
    }

    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        match index {
            0 => {
                let info = &mut *info;
                info.cid = GainProcessor::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Audio Module Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            1 => {
                let info = &mut *info;
                info.cid = GainController::CID;
                info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
                copy_cstring("Component Controller Class", &mut info.category);
                copy_cstring(PLUGIN_NAME, &mut info.name);

                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let instance = match *(cid as *const TUID) {
            GainProcessor::CID => ComWrapper::new(GainProcessor::new()).to_com_ptr::<FUnknown>(),
            GainController::CID => ComWrapper::new(GainController::new()).to_com_ptr::<FUnknown>(),
            _ => None,
        };

        if let Some(instance) = instance {
            let ptr = instance.as_ptr();
            ((*(*ptr).vtbl).queryInterface)(ptr, iid as *mut TUID, obj)
        } else {
            kInvalidArgument
        }
    }
}

#[cfg(target_os = "windows")]
#[no_mangle]
extern "system" fn InitDll() -> bool {
    true
}

#[cfg(target_os = "windows")]
#[no_mangle]
extern "system" fn ExitDll() -> bool {
    true
}

#[cfg(target_os = "macos")]
#[no_mangle]
extern "system" fn bundleEntry(_bundle_ref: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "macos")]
#[no_mangle]
extern "system" fn bundleExit() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[no_mangle]
extern "system" fn ModuleEntry(_library_handle: *mut c_void) -> bool {
    true
}

#[cfg(target_os = "linux")]
#[no_mangle]
extern "system" fn ModuleExit() -> bool {
    true
}

#[no_mangle]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory {}).to_com_ptr::<IPluginFactory>().unwrap().into_raw()
}
