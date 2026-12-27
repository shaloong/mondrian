#![deny(unsafe_code)]
#![doc = include_str!("../README.md")]

use clack_extensions::audio_ports::*;
use clack_extensions::latency::{HostLatency, PluginLatency, PluginLatencyImpl};
use clack_extensions::log::{HostLog, LogSeverity};
use clack_extensions::render::{PluginRender, PluginRenderImpl, RenderMode};
use clack_extensions::state::{PluginState, PluginStateImpl};
use clack_extensions::state_context::{PluginStateContext, PluginStateContextImpl, StateContextType};
use clack_extensions::surround::{
    PluginSurround, PluginSurroundImpl, SurroundChannel, SurroundChannels, SurroundMapWriter,
};
use clack_extensions::tail::{PluginTail, PluginTailImpl, TailLength};
use clack_extensions::thread_check::HostThreadCheck;
use clack_extensions::timer::{HostTimer, PluginTimer, PluginTimerImpl, TimerId};
use clack_plugin::events::event_types::{TransportEvent, TransportFlags};
use clack_plugin::prelude::*;
use clack_plugin::process::audio::ChannelPair;
use clack_plugin::stream::{InputStream, OutputStream};
use std::cell::Cell;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

#[path = "../../native-meter-oracle.rs"]
mod meter_oracle;
mod sleep_probe;

fn meter_transport(
    transport: &clack_plugin::events::event_types::TransportEvent,
    rate: u32,
    frames: usize,
) -> Result<(i64, i32, f32), PluginError> {
    let fail = || PluginError::Message("invalid mode16 meter transport");
    let scaled = i128::from(transport.song_pos_seconds.to_bits()) * i128::from(rate);
    let factor = 1_i128 << 31;
    let sample = i64::try_from(
        scaled / factor
            + if (scaled % factor).abs() * 2 >= factor {
                scaled.signum()
            } else {
                0
            },
    )
    .map_err(|_| fail())?;
    let expected = meter_oracle::expected(sample, rate).ok_or_else(fail)?;
    let beat_scaled = i128::from(expected.quarter_numerator) * (1_i128 << 31);
    let beat_denominator = i128::from(expected.quarter_denominator);
    let beat_ticks = ((beat_scaled.abs() + beat_denominator / 2) / beat_denominator * beat_scaled.signum()) as i64;
    if !(1..=meter_oracle::MAX_BLOCK_FRAMES).contains(&frames)
        || sample
            .checked_add(frames as i64 - 1)
            .and_then(|last| meter_oracle::expected(last, rate))
            .is_none()
    {
        return Err(fail());
    }
    let flags = TransportFlags::HAS_SECONDS_TIMELINE
        | TransportFlags::HAS_BEATS_TIMELINE
        | TransportFlags::HAS_TEMPO
        | TransportFlags::HAS_TIME_SIGNATURE;
    if transport.flags & !TransportFlags::IS_PLAYING != flags
        || transport.header.time() != 0
        || transport.song_pos_beats.to_bits() != beat_ticks
        || transport.tempo.to_bits() != 80_f64.to_bits()
        || transport.tempo_inc != 0.0
        || transport.bar_number != expected.bar
        || transport.bar_start.to_bits() != i64::from(expected.bar) * (7_i64 << 30)
        || (
            transport.time_signature_numerator,
            transport.time_signature_denominator,
        ) != (7, 8)
        || transport.loop_start_beats.to_bits() != 0
        || transport.loop_end_beats.to_bits() != 0
        || transport.loop_start_seconds.to_bits() != 0
        || transport.loop_end_seconds.to_bits() != 0
    {
        return Err(fail());
    }
    let signature = f32::from(transport.time_signature_numerator) / 128.0
        + f32::from(transport.time_signature_denominator) / 1024.0;
    Ok((sample, transport.bar_number, signature))
}

struct StepTempoWindow {
    start: i64,
    tempos: [(usize, f32); 3],
    cycle: bool,
}

impl StepTempoWindow {
    fn read(
        process: Process,
        events: &Events,
        rate: u32,
        frames: usize,
        meter_changes: bool,
    ) -> Result<Self, PluginError> {
        let invalid = || PluginError::Message("invalid step music window");
        let initial = process.transport.ok_or_else(invalid)?;
        let scaled = i128::from(initial.song_pos_seconds.to_bits()) * i128::from(rate);
        let start = i64::try_from((scaled + (1 << 30)) >> 31).map_err(|_| invalid())?;
        let end = start.checked_add(frames as i64).ok_or_else(invalid)?;
        if rate != 48_000 || start < 0 || frames == 0 || end > 2_100 {
            return Err(invalid());
        }
        let cycle = initial.flags.contains(TransportFlags::IS_LOOP_ACTIVE);
        Self::check(initial, start, 0, meter_changes, cycle)?;
        let mut tempos = [(0, initial.tempo as f32); 3];
        let mut input = events.input.iter();
        for (slot, sample) in tempos[1..]
            .iter_mut()
            .zip([7, 12].into_iter().filter(|&sample| start < sample && sample < end))
        {
            let offset = (sample - start) as usize;
            let event = input
                .next()
                .and_then(|event| event.as_event::<TransportEvent>())
                .ok_or_else(invalid)?;
            Self::check(event, sample, offset as u32, meter_changes, cycle)?;
            *slot = (offset, event.tempo as f32);
        }
        if input.next().is_some() {
            return Err(invalid());
        }
        Ok(Self { start, tempos, cycle })
    }

    fn check(
        event: &TransportEvent, sample: i64, offset: u32, meter_changes: bool, cycle: bool,
    ) -> Result<(), PluginError> {
        let (quarters, denominator, tempo) = match sample {
            0..7 => (6 * sample - 67, 144_000, 120.0),
            7..12 => (sample - 9, 12_000, 240.0),
            12..2_100 => (sample - 3, 36_000, 80.0),
            _ => return Err(PluginError::Message("step music sample outside fixture")),
        };
        let beat_ticks =
            ((quarters.abs() * (1 << 31) + denominator / 2) / denominator) * quarters.signum();
        let seconds_ticks = (sample * (1 << 31) + 24_000) / 48_000;
        let mut flags = TransportFlags::HAS_SECONDS_TIMELINE
            | TransportFlags::HAS_BEATS_TIMELINE
            | TransportFlags::HAS_TEMPO
            | TransportFlags::IS_PLAYING;
        let seconds_bounds = [event.loop_start_seconds.to_bits(), event.loop_end_seconds.to_bits()];
        let beat_bounds = [event.loop_start_beats.to_bits(), event.loop_end_beats.to_bits()];
        if cycle {
            flags |= TransportFlags::IS_LOOP_ACTIVE;
            let seconds = |sample| (sample * (1_i64 << 31) + 24_000) / 48_000;
            let first_beat = -((37_i64 * (1 << 31) + 72_000) / 144_000);
            let last_beat = (11_i64 * (1 << 31) + 18_000) / 36_000;
            if seconds_bounds != [seconds(5), seconds(14)]
                || beat_bounds != [first_beat, last_beat]
            {
                return Err(PluginError::Message("invalid step music loop endpoints"));
            }
        } else if seconds_bounds != [0, 0] || beat_bounds != [0, 0] {
            return Err(PluginError::Message("inactive step music has loop bounds"));
        }
        if meter_changes {
            flags |= TransportFlags::HAS_TIME_SIGNATURE;
            let (n, d, bar, beat_n, beat_d): (u16, u16, i32, i64, i64) = match sample {
                ..7 => (4, 4, -1, -4, 1),
                7..12 => (7, 8, 0, -3, 16_000),
                _ => (5, 4, 1, 1, 4_000),
            };
            let ticks = (beat_n.abs() * (1 << 31) + beat_d / 2) / beat_d * beat_n.signum();
            if (event.time_signature_numerator, event.time_signature_denominator) != (n, d)
                || event.bar_number != bar || event.bar_start.to_bits() != ticks
            {
                return Err(PluginError::Message("invalid step meter fields"));
            }
        }
        if event.header.time() != offset
            || event.flags != flags
            || event.tempo != tempo
            || event.tempo_inc != 0.0
            || event.song_pos_beats.to_bits() != beat_ticks
            || event.song_pos_seconds.to_bits() != seconds_ticks
        {
            return Err(PluginError::Message("invalid step music transport event"));
        }
        Ok(())
    }

    fn tempo_at(&self, frame: usize) -> f32 {
        self.tempos
            .iter()
            .filter(|(offset, _)| *offset <= frame)
            .max_by_key(|(offset, _)| *offset)
            .map_or(self.tempos[0].1, |(_, tempo)| *tempo)
    }
}

#[cfg(test)]
mod meter_transport_contracts {
    use super::*;
    use clack_plugin::events::event_types::TransportEvent;
    use clack_plugin::events::{EventFlags, EventHeader};
    use clack_plugin::utils::{BeatTime, SecondsTime};

    fn transport() -> TransportEvent {
        TransportEvent {
            header: EventHeader::new_core(0, EventFlags::empty()),
            flags: TransportFlags::HAS_SECONDS_TIMELINE
                | TransportFlags::HAS_BEATS_TIMELINE
                | TransportFlags::HAS_TEMPO
                | TransportFlags::HAS_TIME_SIGNATURE,
            song_pos_beats: BeatTime::from_bits(-119_305),
            song_pos_seconds: SecondsTime::from_bits(0),
            tempo: 80.0,
            tempo_inc: 0.0,
            loop_start_beats: BeatTime::from_bits(0),
            loop_end_beats: BeatTime::from_bits(0),
            loop_start_seconds: SecondsTime::from_bits(0),
            loop_end_seconds: SecondsTime::from_bits(0),
            bar_start: BeatTime::from_bits(-(7_i64 << 30)),
            bar_number: -1,
            time_signature_numerator: 7,
            time_signature_denominator: 8,
        }
    }

    #[test]
    fn meter_native_oracle_refuses_wrong_or_missing_facts_before_pcm() {
        for playing in [false, true] {
            let mut valid = transport();
            if playing {
                valid.flags |= TransportFlags::IS_PLAYING;
            }
            assert_eq!(meter_transport(&valid, 48_000, 4).unwrap(), (0, -1, 0.0625));
        }
        for case in 0..8 {
            let mut invalid = transport();
            match case {
                0 => invalid.flags.remove(TransportFlags::HAS_TIME_SIGNATURE),
                1 => invalid.bar_start = BeatTime::from_bits(0),
                2 => invalid.bar_number = 0,
                3 => invalid.time_signature_numerator = 4,
                4 => invalid.time_signature_denominator = 4,
                5 => invalid.song_pos_beats = BeatTime::from_bits(-119_304),
                6 => invalid.tempo = 120.0,
                _ => invalid.flags |= TransportFlags::IS_LOOP_ACTIVE,
            }
            assert!(meter_transport(&invalid, 48_000, 4).is_err(), "case={case}");
        }
        assert!(meter_transport(&transport(), 48_000, 5).is_ok());
        assert!(meter_transport(&transport(), 48_000, 16_384).is_ok());
        assert!(meter_transport(&transport(), 48_000, 16_385).is_err());
        assert!(meter_transport(&transport(), 96_000, 4).is_err());
        assert_eq!(
            meter_oracle::pcm_tag(0, 2, 48_000, -1, 0.0625),
            Some(0.0625)
        );
        assert_eq!(meter_oracle::pcm_tag(0, 2, 48_000, 0, 0.0625), Some(0.125));
    }
}

// Only mode15's Windows witness crosses this narrow test-fixture ABI boundary.
// Every successful OpenEvent creates one OwnedHandle; its Drop closes exactly
// once. Each NUL-terminated UTF16 name outlives its synchronous OpenEvent call.
#[cfg(windows)]
#[allow(unsafe_code)]
mod idle_events {
    use clack_plugin::prelude::PluginError;
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn SetEvent(handle: *mut c_void) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn GetLastError() -> u32;
    }
    pub(super) struct Events {
        arm: OwnedHandle,
        witness: OwnedHandle,
    }
    fn open_one(
        nonce: [u8; 16],
        kind: &str,
        access: u32,
    ) -> Result<Option<OwnedHandle>, PluginError> {
        // SAFETY: GetCurrentProcessId has no argument or ownership obligation.
        let pid = unsafe { GetCurrentProcessId() };
        let name: Vec<u16> = format!(
            "Local\\MondrianClapIdle-{pid}-{:032x}-{kind}",
            u128::from_le_bytes(nonce)
        )
        .encode_utf16()
        .chain([0])
        .collect();
        // SAFETY: live UTF16 name; no inherited handle; access is narrowly
        // SYNCHRONIZE for Arm or EVENT_MODIFY_STATE for Witness.
        let raw = unsafe { OpenEventW(access, 0, name.as_ptr()) };
        if raw.is_null() {
            // Earlier probe PIDs have no event. Only the retained target PID
            // receives objects after the parent's last initial owner RPC.
            return if unsafe { GetLastError() } == 2 {
                Ok(None)
            } else {
                Err(PluginError::Message("idle witness OpenEvent failed"))
            };
        }
        // SAFETY: successful OpenEvent transferred this one owned handle.
        Ok(Some(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }
    pub(super) fn open(nonce: [u8; 16]) -> Result<Option<Events>, PluginError> {
        let Some(arm) = open_one(nonce, "Arm", 0x0010_0000)? else {
            return Ok(None);
        };
        let Some(witness) = open_one(nonce, "Witness", 2)? else {
            return Ok(None);
        };
        Ok(Some(Events { arm, witness }))
    }
    impl Events {
        pub(super) fn armed(&self) -> Result<bool, PluginError> {
            // SAFETY: borrowed live event with SYNCHRONIZE permission.
            match unsafe { WaitForSingleObject(self.arm.as_raw_handle(), 0) } {
                0 => Ok(true),
                258 => Ok(false),
                _ => Err(PluginError::Message("idle witness Arm wait failed")),
            }
        }
        pub(super) fn signal(&self) -> Result<(), PluginError> {
            // SAFETY: borrowed live Witness with EVENT_MODIFY_STATE permission.
            if unsafe { SetEvent(self.witness.as_raw_handle()) } == 0 {
                Err(PluginError::Message("idle witness SetEvent failed"))
            } else {
                Ok(())
            }
        }
    }
}

/// CLAP's audio role may coincide with main or run on another physical thread.
#[derive(Clone, Copy, Debug)]
enum RoleRequirement {
    Main,
    Audio,
    MainOrAudio,
}

impl RoleRequirement {
    fn accepts(self, main: Option<bool>, audio: Option<bool>, on_initial_main: bool) -> bool {
        // Verify the host's main identity independently of its symbolic audio
        // role; a host must not label every audio callback as main.
        if main != Some(on_initial_main) { return false; }
        match self {
            Self::Main => on_initial_main,
            Self::Audio => audio == Some(true),
            Self::MainOrAudio => on_initial_main || audio == Some(true),
        }
    }
}

/// Independent native sidechain signal oracle.
pub struct SidechainFixture;

impl Plugin for SidechainFixture {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared<'a>;
    type MainThread<'a> = Main<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared<'_>>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginState>()
            .register::<PluginStateContext>()
            .register::<PluginLatency>()
            .register::<PluginTail>()
            .register::<PluginRender>()
            .register::<PluginSurround>()
            .register::<PluginTimer>();
    }
}

impl DefaultPluginFactory for SidechainFixture {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("org.mondrian.fixture.sidechain", "Sidechain Signal Fixture")
    }

    fn new_shared(host: HostSharedHandle<'_>) -> Result<Shared<'_>, PluginError> {
        let shared = Shared {
            host,
            initial_main_thread: std::thread::current().id(),
            role_valid: AtomicBool::new(true),
            render_mode: AtomicU8::new(0),
            active: AtomicBool::new(false),
            restart_seen: AtomicBool::new(false),
            restart_after_frames: AtomicU32::new(DEFAULT_RESTART_THRESHOLD),
            port_name_phase: AtomicU8::new(0),
            repeat_restart_count: AtomicU8::new(0),
            configured_latency: AtomicU32::new(3),
            mode: AtomicU8::new(0),
            gain: AtomicU32::new(1.0_f32.to_bits()),
            sleep_main_wake_pending: AtomicBool::new(false),
        };
        shared.check_role(RoleRequirement::Main)?;
        if let Some(check) = host.get_extension::<HostThreadCheck>() {
            let background_ok = std::thread::scope(|scope| {
                scope.spawn(move || check.is_main_thread(&host) == Some(false)
                    && check.is_audio_thread(&host) == Some(false))
                    .join().map_err(|_| PluginError::Message("background thread check failed"))
            })?;
            if !background_ok { return Err(PluginError::Message("background thread was misidentified")); }
        }
        host.request_callback();
        Ok(shared)
    }

    fn new_main_thread<'a>(
        host: HostMainThreadHandle<'a>,
        shared: &'a Shared<'a>,
    ) -> Result<Main<'a>, PluginError> {
        Ok(Main(shared, host, Cell::new(TimerFixtureState::Dormant), Cell::new(None), Cell::new(None)))
    }
}

/// State restored before native port inspection and activation.
pub struct Shared<'a> {
    host: HostSharedHandle<'a>,
    initial_main_thread: std::thread::ThreadId,
    role_valid: AtomicBool,
    render_mode: AtomicU8,
    active: AtomicBool,
    restart_seen: AtomicBool,
    restart_after_frames: AtomicU32,
    port_name_phase: AtomicU8,
    repeat_restart_count: AtomicU8,
    configured_latency: AtomicU32,
    mode: AtomicU8,
    gain: AtomicU32,
    sleep_main_wake_pending: AtomicBool,
}
impl<'a> PluginShared<'a> for Shared<'a> {}

impl Shared<'_> {
    fn check_role(&self, requirement: RoleRequirement) -> Result<(), PluginError> {
        let valid = self.host.get_extension::<HostThreadCheck>().is_some_and(|check| {
            requirement.accepts(
                check.is_main_thread(&self.host),
                check.is_audio_thread(&self.host),
                std::thread::current().id() == self.initial_main_thread,
            )
        });
        if !valid { self.role_valid.store(false, Ordering::Relaxed); }
        if self.role_valid.load(Ordering::Relaxed) { Ok(()) }
        else { Err(PluginError::Message("invalid host thread role")) }
    }

    fn emit_logs(&self, message: &'static std::ffi::CStr) -> Result<(), PluginError> {
        let logger=self.host.get_extension::<HostLog>()
            .ok_or(PluginError::Message("standard host log extension unavailable"))?;
        for severity in [LogSeverity::Debug,LogSeverity::Info,LogSeverity::Warning,
            LogSeverity::Error,LogSeverity::Fatal,LogSeverity::HostMisbehaving,LogSeverity::PluginMisbehaving] {
            logger.log(&self.host,severity,message);
        }
        Ok(())
    }

    fn delay_frames(&self) -> usize {
        self.configured_latency.load(Ordering::Relaxed) as usize
    }

    fn next_activation_delay_frames(&self) -> u32 {
        match self.mode.load(Ordering::Relaxed) {
            SURROUND_RESCAN_BASE | SURROUND_RESCAN_EXTENDED => 0,
            12 | sleep_probe::MODE | sleep_probe::QUIET_MODE | sleep_probe::TAIL_MODE | sleep_probe::DYNAMIC_TAIL_MODE => 0,
            13 => 3 + 4 * u32::from(self.repeat_restart_count.load(Ordering::Relaxed)),
            3 if self.render_mode.load(Ordering::Relaxed) == 1 => 5,
            7..=9 if self.restart_seen.load(Ordering::Relaxed) => 7,
            _ => 3,
        }
    }
}

impl Drop for Shared<'_> {
    fn drop(&mut self) { let _ = self.check_role(RoleRequirement::Main); }
}

const TIMER_RETIREMENT_MODE: u8 = 30;
const MIXED_OUTPUT_MODE: u8 = 31;
const RESTART_MONO_OUTPUT_MODE: u8 = 32;
const RESTART_STEREO_OUTPUT_MODE: u8 = 33;
const RESTART_OUTPUT_SET_BASE_MODE: u8 = 34;
const RESTART_OUTPUT_SET_EXTENDED_MODE: u8 = 35;
const RESTART_REMOVE_ROUTED_OUTPUT_MODE: u8 = 36;
const RESTART_INPUT_SET_BASE_MODE: u8 = 37;
const RESTART_INPUT_SET_EXTENDED_MODE: u8 = 38;
const RESTART_REMOVE_ROUTED_INPUT_MODE: u8 = 39;
const WITHOUT_ROUTED_INPUT_MODE: u8 = 40;
const RESCAN_INPUT_SET_BASE_MODE: u8 = 41;
const RESCAN_INPUT_SET_EXTENDED_MODE: u8 = 42;
const RESCAN_PORT_NAMES_MODE: u8 = 43;
const RESCAN_OUTPUT_NAMES_MODE: u8 = 44;
const STATIC_OUTPUT_NAMES_MODE: u8 = 45;
const RESCAN_BUFFER_HINTS_BASE_MODE: u8 = 46;
const RESCAN_BUFFER_HINTS_ENABLED_MODE: u8 = 47;
const RESCAN_MAIN_ROLE_BASE_MODE: u8 = 48;
const RESCAN_MAIN_ROLE_REMOVED_MODE: u8 = 49;
const STEP_METER_MODE: u8 = 50;
const SURROUND_RESCAN_BASE: u8 = 51;
const SURROUND_RESCAN_EXTENDED: u8 = 52;
const SURROUND_ORDER: [SurroundChannel; 6] = [
    SurroundChannel::SideRight,
    SurroundChannel::FrontCenter,
    SurroundChannel::FrontLeft,
    SurroundChannel::LowFrequency,
    SurroundChannel::SideLeft,
    SurroundChannel::FrontRight,
];

fn surround_rescan_mode(mode: u8) -> bool {
    matches!(mode, SURROUND_RESCAN_BASE | SURROUND_RESCAN_EXTENDED)
}

fn extended_input_set(mode: u8) -> bool {
    matches!(
        mode,
        RESTART_INPUT_SET_EXTENDED_MODE | RESCAN_INPUT_SET_EXTENDED_MODE | SURROUND_RESCAN_EXTENDED
    )
}
const TIMER_RETIREMENT_AUDIT: &str = "MONDRIAN_CLAP_TIMER_RETIREMENT_AUDIT";

#[derive(Clone, Copy)]
enum TimerFixtureState {
    Dormant,
    Registered { a: TimerId, b: TimerId },
    IdleRegistered { id: TimerId, awaiting_arm: bool },
    RetirementRegistered { id: TimerId, phase: RetirementTimerPhase },
    Finished,
}

#[derive(Clone, Copy)]
enum RetirementTimerPhase {
    AwaitingCallback,
    AwaitingArm,
    ArmObserved,
    IdleObserved,
}

/// Main-thread port metadata, state and owned timer adapter.
pub struct Main<'a>(
    &'a Shared<'a>,
    HostMainThreadHandle<'a>,
    Cell<TimerFixtureState>,
    Cell<Option<BeatReference>>,
    Cell<Option<[u8; 16]>>, // mode15 configuration nonce, never native timing.
);

/// Mode11's independent expected reference, configured by the test state rather
/// than copied from the transport being checked. No other mode consumes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BeatReference {
    zero_numerator: i64,
    zero_denominator: i64,
    duration_numerator: i64,
    duration_denominator: i64,
}

impl BeatReference {
    const DEFAULT: Self = Self {
        zero_numerator: -19,
        zero_denominator: 7,
        duration_numerator: 3,
        duration_denominator: 4,
    };

    fn fields(self) -> [i64; 4] {
        [
            self.zero_numerator,
            self.zero_denominator,
            self.duration_numerator,
            self.duration_denominator,
        ]
    }

    fn read_optional(input: &mut impl Read) -> Result<Option<Self>, PluginError> {
        let mut bytes = [0_u8; 32];
        if input.read(&mut bytes[..1])? == 0 {
            return Ok(None);
        }
        input.read_exact(&mut bytes[1..])?;
        let mut extra = [0_u8; 1];
        if input.read(&mut extra)? != 0 {
            return Err(PluginError::Message("extra mode11 reference bytes"));
        }
        let mut fields = [0_i64; 4];
        for (field, bytes) in fields.iter_mut().zip(bytes.chunks_exact(8)) {
            *field = i64::from_le_bytes(bytes.try_into().expect("fixed eight-byte field"));
        }
        let [zero_numerator, zero_denominator, duration_numerator, duration_denominator] = fields;
        if zero_denominator <= 0 || duration_numerator <= 0 || duration_denominator <= 0 {
            return Err(PluginError::Message("invalid mode11 reference"));
        }
        Ok(Some(Self {
            zero_numerator,
            zero_denominator,
            duration_numerator,
            duration_denominator,
        }))
    }

    fn tempo(self) -> f64 {
        60.0 * self.duration_denominator as f64 / self.duration_numerator as f64
    }

    fn ticks(self, sample: i64, rate: u32) -> Result<i64, PluginError> {
        // This independent fixture oracle admits only the finite test vectors
        // whose complete ratio fits i128. It never calls the host's lowering.
        let overflow = || PluginError::Message("mode11 oracle ratio overflow");
        let difference = i128::from(sample)
            .checked_mul(i128::from(self.zero_denominator))
            .and_then(|value| value.checked_sub(i128::from(self.zero_numerator) * i128::from(rate)))
            .ok_or_else(overflow)?;
        let numerator = difference
            .checked_mul(i128::from(self.duration_denominator))
            .and_then(|value| value.checked_mul(1_i128 << 31))
            .ok_or_else(overflow)?;
        let denominator = i128::from(rate)
            .checked_mul(i128::from(self.zero_denominator))
            .and_then(|value| value.checked_mul(i128::from(self.duration_numerator)))
            .filter(|value| *value > 0)
            .ok_or_else(overflow)? as u128;
        let magnitude = numerator.unsigned_abs();
        let quotient = magnitude / denominator;
        let remainder = magnitude % denominator;
        let rounded = quotient
            .checked_add(u128::from(remainder >= denominator - remainder))
            .ok_or_else(overflow)?;
        let signed = i128::try_from(rounded).map_err(|_| overflow())?;
        let signed = if numerator < 0 { -signed } else { signed };
        i64::try_from(signed).map_err(|_| overflow())
    }
}

impl Main<'_> {
    fn timer_log(&self, message: &'static std::ffi::CStr) -> Result<(), PluginError> {
        let logger = self
            .0
            .host
            .get_extension::<HostLog>()
            .ok_or(PluginError::Message("timer fixture requires host log"))?;
        logger.log(&self.0.host, LogSeverity::Info, message);
        Ok(())
    }

    fn timer_main_role(&self) -> Result<(), PluginError> {
        self.0.check_role(RoleRequirement::Main)?;
        let check = self
            .0
            .host
            .get_extension::<HostThreadCheck>()
            .ok_or(PluginError::Message("timer fixture requires thread check"))?;
        if check.is_main_thread(&self.0.host) != Some(true)
            || check.is_audio_thread(&self.0.host) != Some(false)
        {
            return Err(PluginError::Message(
                "timer callback must be main, not audio",
            ));
        }
        Ok(())
    }

    fn register_fixture_timers(&self) -> Result<(), PluginError> {
        self.timer_main_role()?;
        // Never register again after a failure or after A consumes this pair.
        self.2.set(TimerFixtureState::Finished);
        let timer = self
            .1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("standard host timer unavailable"))?;
        let a = timer.register_timer(&self.1, 1)?;
        self.timer_log(c"timer:registered:A")?;
        let b = timer.register_timer(&self.1, 1)?;
        if a == b {
            return Err(PluginError::Message("live timer IDs must be distinct"));
        }
        let registered_b = std::time::Instant::now();
        self.2.set(TimerFixtureState::Registered { a, b });
        self.timer_log(c"timer:registered:B-distinct")?;
        // This owned mode creates a due pair, not a cadence benchmark. The
        // current host assigns the first two empty slots to A then B. Its
        // service_main_tick samples due time AFTER this main callback returns,
        // so both registered one-millisecond deadlines must be in that snapshot.
        // No DSP callback sleeps, and no independent idle scheduling is claimed.
        std::thread::sleep(std::time::Duration::from_millis(2));
        if registered_b.elapsed() < std::time::Duration::from_millis(1) {
            return Err(PluginError::Message("timer due-pair precondition failed"));
        }
        self.timer_log(c"timer:both-due-before-main-return")
    }

    fn consume_fixture_timer(&self, id: TimerId) -> Result<(), PluginError> {
        self.timer_main_role()?;
        let TimerFixtureState::Registered { a, b } = self.2.get() else {
            return Err(PluginError::Message("unexpected repeated timer callback"));
        };
        if id != a {
            return Err(PluginError::Message(
                "B must be skipped after A unregisters it",
            ));
        }
        self.2.set(TimerFixtureState::Finished);
        self.timer_log(c"timer:A:main=true:audio=false")?;
        let timer = self
            .1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("standard host timer disappeared"))?;
        timer.unregister_timer(&self.1, b)?;
        self.timer_log(c"timer:unregistered:B")?;
        timer.unregister_timer(&self.1, a)?;
        self.timer_log(c"timer:unregistered:A")?;
        if timer.unregister_timer(&self.1, b).is_ok() {
            return Err(PluginError::Message("duplicate B unregister must fail"));
        }
        self.timer_log(c"timer:duplicate-unregister:B:refused")?;
        if timer.unregister_timer(&self.1, a).is_ok() {
            return Err(PluginError::Message("duplicate A unregister must fail"));
        }
        self.timer_log(c"timer:duplicate-unregister:A:refused")
    }
}

#[cfg(windows)]
impl Main<'_> {
    fn register_idle_timer(&self) -> Result<(), PluginError> {
        self.timer_main_role()?;
        if self.4.get().is_none() {
            return Err(PluginError::Message("idle nonce absent"));
        }
        let timer = self
            .1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("idle host timer absent"))?;
        let id = timer.register_timer(&self.1, 1)?;
        self.2.set(TimerFixtureState::IdleRegistered { id, awaiting_arm: false });
        self.timer_log(c"idle:registered")
    }
    fn consume_idle_timer(&self, actual_id: TimerId) -> Result<(), PluginError> {
        self.timer_main_role()?;
        let TimerFixtureState::IdleRegistered { id, awaiting_arm } = self.2.get() else {
            return Err(PluginError::Message("idle timer repeated after finish"));
        };
        if id != actual_id {
            return Err(PluginError::Message("wrong idle timer id"));
        }
        let nonce = self.4.get().ok_or(PluginError::Message("idle nonce absent"))?;
        let Some(events) = idle_events::open(nonce)? else {
            return Ok(());
        };
        let armed = events.armed()?;
        if !awaiting_arm {
            if armed {
                return Err(PluginError::Message("idle Arm preceded first witness"));
            }
            self.2.set(TimerFixtureState::IdleRegistered { id, awaiting_arm: true });
            self.timer_log(c"idle:disarmed:main=true:audio=false")?;
            events.signal()?;
            // The parent may arm immediately after this signal. This callback
            // must return: only a later host timer tick can finish the handshake.
            return Ok(());
        }
        if !armed {
            return Ok(());
        }
        let timer = self
            .1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("idle host timer absent"))?;
        timer.unregister_timer(&self.1, id)?;
        self.2.set(TimerFixtureState::Finished);
        self.timer_log(c"idle:armed:main=true:audio=false:unregistered")?;
        events.signal()
    }
}

fn timer_retirement_audit_path() -> Result<std::path::PathBuf, PluginError> {
    let directory = std::env::var_os(TIMER_RETIREMENT_AUDIT)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or(PluginError::Message("timer retirement audit directory is absent"))?;
    Ok(directory.join(format!("{}.audit", std::process::id())))
}

impl Main<'_> {
    fn register_retirement_timer(&self) -> Result<(), PluginError> {
        self.timer_main_role()?;
        let timer = self
            .1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("standard host timer unavailable"))?;
        let id = timer.register_timer(&self.1, 10)?;
        self.2.set(TimerFixtureState::RetirementRegistered {
            id,
            phase: RetirementTimerPhase::AwaitingCallback,
        });
        Ok(())
    }

    fn observe_retirement_timer(&self, id: TimerId) -> Result<(), PluginError> {
        self.timer_main_role()?;
        use RetirementTimerPhase::{ArmObserved, AwaitingArm, AwaitingCallback, IdleObserved};

        let TimerFixtureState::RetirementRegistered { id: registered, phase } = self.2.get()
        else {
            return Err(PluginError::Message("callback without a retirement timer"));
        };
        if id != registered {
            return Err(PluginError::Message("retirement timer ID changed"));
        }
        if matches!(phase, IdleObserved) {
            return Ok(());
        }
        let path = timer_retirement_audit_path()?;
        let (mut audit, record, next) = match phase {
            AwaitingCallback => (std::fs::File::create_new(path)?, "callback", AwaitingArm),
            AwaitingArm if path.with_extension("arm").is_file() => (
                std::fs::OpenOptions::new().append(true).open(path)?,
                "armed",
                ArmObserved,
            ),
            ArmObserved => (
                std::fs::OpenOptions::new().append(true).open(path)?,
                "idle",
                IdleObserved,
            ),
            AwaitingArm | IdleObserved => return Ok(()),
        };
        writeln!(audit, "{record}")?;
        self.2.set(TimerFixtureState::RetirementRegistered { id, phase: next });
        Ok(())
    }

    fn unregister_retirement_timer(&self, id: TimerId) -> Result<(), PluginError> {
        self.timer_main_role()?;
        self.1
            .get_extension::<HostTimer>()
            .ok_or(PluginError::Message("host timer unavailable during destroy"))?
            .unregister_timer(&self.1, id)?;
        Ok(())
    }
}

impl Drop for Main<'_> {
    fn drop(&mut self) {
        if let TimerFixtureState::RetirementRegistered { id, .. } = self.2.get() {
            let unregistered = self.unregister_retirement_timer(id).is_ok();
            if let Ok(path) = timer_retirement_audit_path()
                && let Ok(mut audit) = std::fs::OpenOptions::new().append(true).open(path)
            {
                let result = if unregistered { "destroy:unregistered" } else { "destroy:refused" };
                let _ = writeln!(audit, "{result}");
            }
        }
    }
}

impl<'a> PluginMainThread<'a, Shared<'a>> for Main<'a> {
    fn on_main_thread(&self) {
        let _ = self.0.check_role(RoleRequirement::Main);
        sleep_probe::service_main_wake(self.0);
        let mode = self.0.mode.load(Ordering::Relaxed);
        let next = match mode {
            SURROUND_RESCAN_BASE => {
                Some((SURROUND_RESCAN_EXTENDED, AudioPortRescanFlags::LIST))
            }
            RESCAN_INPUT_SET_BASE_MODE => {
                Some((RESCAN_INPUT_SET_EXTENDED_MODE, AudioPortRescanFlags::LIST))
            }
            RESCAN_INPUT_SET_EXTENDED_MODE => {
                Some((RESCAN_INPUT_SET_BASE_MODE, AudioPortRescanFlags::LIST))
            }
            RESCAN_BUFFER_HINTS_BASE_MODE | RESCAN_BUFFER_HINTS_ENABLED_MODE => {
                let next = if mode == RESCAN_BUFFER_HINTS_BASE_MODE {
                    RESCAN_BUFFER_HINTS_ENABLED_MODE
                } else {
                    RESCAN_BUFFER_HINTS_BASE_MODE
                };
                Some((next, AudioPortRescanFlags::FLAGS | AudioPortRescanFlags::IN_PLACE_PAIR))
            }
            RESCAN_MAIN_ROLE_BASE_MODE => {
                Some((RESCAN_MAIN_ROLE_REMOVED_MODE, AudioPortRescanFlags::FLAGS))
            }
            _ => None,
        };
        if let Some((next, flags)) = next
            && !self.0.active.load(Ordering::Relaxed)
            && self.0.restart_seen.swap(false, Ordering::Relaxed)
            && let Some(ports) = self.1.get_extension::<HostAudioPorts>()
            && flags.iter().all(|flag| ports.is_rescan_flag_supported(&self.1, flag))
        {
            // Publish new port facts on the inactive main role after negotiation.
            self.0.mode.store(next, Ordering::Relaxed);
            ports.rescan(&self.1, flags);
        }
        if matches!(self.0.mode.load(Ordering::Relaxed), RESCAN_PORT_NAMES_MODE | RESCAN_OUTPUT_NAMES_MODE)
            && self.0.active.load(Ordering::Relaxed)
            && self.0.port_name_phase.load(Ordering::Relaxed) == 1
            && let Some(ports) = self.1.get_extension::<HostAudioPorts>()
            && ports.is_rescan_flag_supported(&self.1, AudioPortRescanFlags::NAMES)
        {
            self.0.port_name_phase.store(2, Ordering::Relaxed);
            ports.rescan(&self.1, AudioPortRescanFlags::NAMES);
        }
        if self.0.mode.load(Ordering::Relaxed) == 14
            && matches!(self.2.get(), TimerFixtureState::Dormant)
            && self.register_fixture_timers().is_err()
        {
            let _ = self.timer_log(c"timer:registration-failed");
        }
        if self.0.mode.load(Ordering::Relaxed) == TIMER_RETIREMENT_MODE
            && matches!(self.2.get(), TimerFixtureState::Dormant)
            && self.register_retirement_timer().is_err()
        {
            let _ = self.timer_log(c"retirement-timer:registration-failed");
        }
        #[cfg(windows)]
        if self.0.mode.load(Ordering::Relaxed) == 15
            && matches!(self.2.get(), TimerFixtureState::Dormant)
            && self.register_idle_timer().is_err()
        {
            let _ = self.timer_log(c"idle:registration-failed");
        }
    }
}

impl PluginTimerImpl for Main<'_> {
    fn on_timer(&self, id: TimerId) {
        #[cfg(windows)]
        if self.0.mode.load(Ordering::Relaxed) == 15 {
            if self.consume_idle_timer(id).is_err() {
                let _ = self.timer_log(c"idle:callback-failed");
            }
            return;
        }
        if self.0.mode.load(Ordering::Relaxed) == TIMER_RETIREMENT_MODE {
            if self.observe_retirement_timer(id).is_err() {
                let _ = self.timer_log(c"retirement-timer:callback-failed");
            }
            return;
        }
        if self.consume_fixture_timer(id).is_err() {
            let _ = self.timer_log(c"timer:unexpected-callback-or-unregister-failure");
        }
    }
}

impl PluginStateImpl for Main<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        self.0.check_role(RoleRequirement::Main)?;
        output.write_all(&[self.0.mode.load(Ordering::Relaxed)])?;
        output.write_all(&self.0.gain.load(Ordering::Relaxed).to_le_bytes())?;
        if topology_restart(self.0.mode.load(Ordering::Relaxed)) {
            let threshold = self.0.restart_after_frames.load(Ordering::Relaxed);
            if threshold != DEFAULT_RESTART_THRESHOLD {
                output.write_all(&threshold.to_le_bytes())?;
            }
        }
        if self.0.mode.load(Ordering::Relaxed) == 15 {
            output.write_all(&self.4.get().ok_or(PluginError::Message("idle nonce absent"))?)?;
        }
        if (7..=9).contains(&self.0.mode.load(Ordering::Relaxed)) {
            output.write_all(&[u8::from(self.0.restart_seen.load(Ordering::Relaxed))])?;
        }
        if self.0.mode.load(Ordering::Relaxed) == 13 {
            output.write_all(&[self.0.repeat_restart_count.load(Ordering::Relaxed)])?;
        }
        if self.0.mode.load(Ordering::Relaxed) == 11
            && let Some(reference) = self.3.get()
        {
            for field in reference.fields() {
                output.write_all(&field.to_le_bytes())?;
            }
        }
        if self.0.restart_seen.load(Ordering::Relaxed)
            && self.0.configured_latency.load(Ordering::Relaxed) == 7 {
            match self.0.mode.load(Ordering::Relaxed) {
                // A second same-bit callback arrives inside actual state capture.
                8 => self.0.host.request_restart(),
                // Deliberately ignore the failed native write. The host's own
                // writer must prevent publication of truncated configuration.
                9 => { let oversized = [0_u8; 70 * 1024]; let _ = output.write(&oversized); }
                _ => {}
            }
        }
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        self.0.check_role(RoleRequirement::Main)?;
        let mut bytes = [0; 5];
        input.read_exact(&mut bytes)?;
        let gain = configuration_gain(bytes)?;
        let threshold = if topology_restart(bytes[0]) {
            read_restart_threshold(input)?
        } else {
            DEFAULT_RESTART_THRESHOLD
        };
        let nonce = if bytes[0] == 15 {
            let mut nonce = [0; 16];
            input.read_exact(&mut nonce)?;
            if nonce == [0; 16] { return Err(PluginError::Message("zero idle nonce")); }
            Some(nonce)
        } else { None };
        self.4.set(nonce);
        let restart_seen = if (7..=9).contains(&bytes[0]) {
            let mut flag = [0];
            input.read_exact(&mut flag)?;
            if flag[0] > 1 { return Err(PluginError::Message("invalid fixture restart flag")); }
            flag[0] != 0
        } else { false };
        let repeat_restart_count = if bytes[0] == 13 {
            read_repeat_restart_count(input)?
        } else { 0 };
        let reference = if bytes[0] == 11 { BeatReference::read_optional(input)? } else { None };
        self.3.set(reference);
        self.0.repeat_restart_count.store(repeat_restart_count, Ordering::Relaxed);
        self.0.restart_after_frames.store(threshold, Ordering::Relaxed);
        self.0.restart_seen.store(restart_seen, Ordering::Relaxed);
        self.0.mode.store(bytes[0], Ordering::Relaxed);
        self.0.gain.store(gain.to_bits(), Ordering::Relaxed);
        Ok(())
    }
}

// Keep the legacy state readable through both extensions. A project stream
// can carry the restart profile in a trailing field that the base load ignores.
impl PluginStateContextImpl for Main<'_> {
    fn save(
        &self,
        output: &mut OutputStream,
        context: StateContextType,
    ) -> Result<(), PluginError> {
        PluginStateImpl::save(self, output)?;
        if context == StateContextType::ForProject
            && (self.0.mode.load(Ordering::Relaxed) == 0
                || (self.0.mode.load(Ordering::Relaxed) == 7
                    && self.0.restart_seen.load(Ordering::Relaxed)))
        {
            output.write_all(b"P")?;
        }
        Ok(())
    }

    fn load(
        &self,
        input: &mut InputStream,
        context: StateContextType,
    ) -> Result<(), PluginError> {
        PluginStateImpl::load(self, input)?;
        if context == StateContextType::ForProject && self.0.mode.load(Ordering::Relaxed) == 7 {
            let mut trailer = [0; 1];
            if input.read(&mut trailer)? != 0 {
                if trailer != *b"P" {
                    return Err(PluginError::Message("invalid project state trailer"));
                }
                self.0.restart_seen.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

impl PluginRenderImpl for Main<'_> {
    fn has_hard_realtime_requirement(&self) -> bool {
        let _ = self.0.check_role(RoleRequirement::Main);
        self.0.mode.load(Ordering::Relaxed) == 4
    }

    fn set(&self, mode: RenderMode) -> Result<(), PluginError> {
        self.0.check_role(RoleRequirement::Main)?;
        if self.0.mode.load(Ordering::Relaxed) == 5 && mode == RenderMode::Offline {
            return Err(PluginError::Message("fixture declined offline render"));
        }
        self.0.render_mode.store((mode == RenderMode::Offline) as u8, Ordering::Relaxed);
        Ok(())
    }
}

impl PluginLatencyImpl for Main<'_> {
    fn get(&self) -> u32 {
        if self.0.check_role(RoleRequirement::Main).is_ok() && self.0.active.load(Ordering::Relaxed) {
            self.0.delay_frames() as u32
        } else {
            u32::MAX
        }
    }
}

impl PluginAudioPortsImpl for Main<'_> {
    fn count(&self, is_input: bool) -> u32 {
        let _ = self.0.check_role(RoleRequirement::Main);
        let mode = self.0.mode.load(Ordering::Relaxed);
        if mode == STATIC_OUTPUT_NAMES_MODE && self.0.active.load(Ordering::Relaxed) {
            return 0;
        }
        if is_input {
            match mode {
                RESCAN_OUTPUT_NAMES_MODE | STATIC_OUTPUT_NAMES_MODE => 1,
                2 | WITHOUT_ROUTED_INPUT_MODE => 2,
                _ if extended_input_set(mode) => 4,
                _ => 3,
            }
        } else if mode == RESTART_OUTPUT_SET_EXTENDED_MODE {
            3
        } else if matches!(
            mode,
            MIXED_OUTPUT_MODE
                | RESTART_MONO_OUTPUT_MODE
                | RESTART_STEREO_OUTPUT_MODE
                | RESTART_OUTPUT_SET_BASE_MODE
                | RESTART_REMOVE_ROUTED_OUTPUT_MODE
                | RESCAN_PORT_NAMES_MODE
                | RESCAN_OUTPUT_NAMES_MODE
                | STATIC_OUTPUT_NAMES_MODE
        ) || sleep_probe::renders_auxiliary(mode)
        {
            2
        } else {
            1
        }
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index >= self.count(is_input) {
            return;
        }
        let reversed = self.0.mode.load(Ordering::Relaxed) == 1;
        let mode = self.0.mode.load(Ordering::Relaxed);
        let mono = (matches!(mode, 17 | 19 | 22 | 23) && is_input && index == 1)
            || (matches!(mode, 18 | 24) && (index == 0 || (is_input && index == 2)))
            || (matches!(
                mode,
                MIXED_OUTPUT_MODE | RESTART_MONO_OUTPUT_MODE | RESTART_OUTPUT_SET_EXTENDED_MODE
            ) && !is_input
                && index == 1);
        let swapped = reversed
            || (is_input && mode == WITHOUT_ROUTED_INPUT_MODE)
            || (!is_input && mode == RESTART_OUTPUT_SET_EXTENDED_MODE);
        let extended_input = is_input && extended_input_set(mode);
        let mono = mono || (extended_input && index == 1);
        let main = index == 0 && !(is_input && mode == RESCAN_MAIN_ROLE_REMOVED_MODE);
        let surround = main && surround_rescan_mode(mode);
        let buffer_hints = mode == RESCAN_BUFFER_HINTS_ENABLED_MODE && main;
        let mut flags = AudioPortFlags::empty();
        flags.set(AudioPortFlags::IS_MAIN, main);
        flags.set(AudioPortFlags::REQUIRES_COMMON_SAMPLE_SIZE, buffer_hints);
        let id = match index {
            0 => 0,
            1 if extended_input => 19,
            2 if extended_input || swapped => 11,
            1 if !swapped => 11,
            _ => 7,
        };
        writer.set(&AudioPortInfo {
            id: ClapId::new(id),
            name: match (is_input, index, mode, id) {
                (false, _, RESCAN_PORT_NAMES_MODE | RESCAN_OUTPUT_NAMES_MODE, _)
                    if self.0.port_name_phase.load(Ordering::Relaxed) == 2 =>
                {
                    if index == 0 { "主输出更新 🔊" } else { "分轨更新 🎚" }
                }
                (false, 1, RESCAN_PORT_NAMES_MODE | RESCAN_OUTPUT_NAMES_MODE, _) => "分轨",
                (false, 0, STATIC_OUTPUT_NAMES_MODE, _) => "静态主输出",
                (false, 1, STATIC_OUTPUT_NAMES_MODE, _) => "静态分轨",
                (true, 0, RESCAN_PORT_NAMES_MODE, _) => {
                    if self.0.port_name_phase.load(Ordering::Relaxed) == 2 {
                        "主输入更新 🎙"
                    } else {
                        "主输入"
                    }
                }
                (_, 0, _, _) => "Main",
                (_, _, 2, _) => "   ",
                (true, _, RESCAN_PORT_NAMES_MODE, 11)
                    if self.0.port_name_phase.load(Ordering::Relaxed) == 2 =>
                {
                    "侧链更新 🔊"
                }
                (_, _, 1, _) | (_, _, _, 11) => "压缩探测 🙂",
                (_, _, _, 19) => "附加探测",
                _ => "备用探测",
            }
            .as_bytes(),
            channel_count: if surround { SURROUND_ORDER.len() as u32 } else if mono { 1 } else { 2 },
            flags,
            port_type: if surround {
                Some(AudioPortType::SURROUND)
            } else if mode == 23 {
                None
            } else if mode == 24 {
                Some(AudioPortType(c""))
            } else {
                Some(if mono {
                    AudioPortType::MONO
                } else {
                    AudioPortType::STEREO
                })
            },
            in_place_pair: buffer_hints.then(|| ClapId::new(id)),
        });
    }
}

impl PluginSurroundImpl for Main<'_> {
    fn is_channel_mask_supported(&self, mask: SurroundChannels) -> bool {
        let expected = SURROUND_ORDER
            .into_iter()
            .fold(0, |bits, channel| bits | (1 << channel.to_raw()));
        surround_rescan_mode(self.0.mode.load(Ordering::Relaxed)) && mask.bits() == expected
    }

    fn get_channel_map(&self, _: bool, port_index: u32, writer: &mut SurroundMapWriter) {
        if port_index == 0 && surround_rescan_mode(self.0.mode.load(Ordering::Relaxed)) {
            writer.set(SURROUND_ORDER);
        }
    }
}

const ECHO_FRAMES: usize = 256;

// Only the existing five-byte mode/gain header is configuration. Modes 7–9
// retain their separate restart flag; mode12 never serializes its live ring.
// Isolated mode13 appends only a bounded configuration generation 0..=2.
// Mode15 appends a fixed 16-byte Windows event nonce; no live timer state is saved.
fn configuration_gain(bytes: [u8; 5]) -> Result<f32, PluginError> {
    let gain = f32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    if bytes[0] > SURROUND_RESCAN_EXTENDED || !gain.is_finite() || !(0.0..=1.0).contains(&gain) {
        return Err(PluginError::Message("invalid fixture state"));
    }
    Ok(gain)
}

// Optional per-activation timing for topology tests. Short-block probes
// use the original nine-frame threshold. Export supplies a later boundary
// so that the first PCM window can commit before the next request.
const DEFAULT_RESTART_THRESHOLD: u32 = 9;

fn read_restart_threshold(input: &mut impl Read) -> Result<u32, PluginError> {
    let mut bytes = [0; 4];
    if input.read(&mut bytes[..1])? == 0 {
        return Ok(DEFAULT_RESTART_THRESHOLD);
    }
    input.read_exact(&mut bytes[1..])?;
    Ok(u32::from_le_bytes(bytes))
}

fn topology_restart(mode: u8) -> bool {
    matches!(
        mode,
        19..=22
            | RESTART_MONO_OUTPUT_MODE
            | RESTART_STEREO_OUTPUT_MODE
            | RESTART_OUTPUT_SET_BASE_MODE
            | RESTART_OUTPUT_SET_EXTENDED_MODE
            | RESTART_REMOVE_ROUTED_OUTPUT_MODE
            | RESTART_INPUT_SET_BASE_MODE
            | RESTART_INPUT_SET_EXTENDED_MODE
            | RESTART_REMOVE_ROUTED_INPUT_MODE
            | RESCAN_INPUT_SET_BASE_MODE
            | RESCAN_INPUT_SET_EXTENDED_MODE
            | RESCAN_BUFFER_HINTS_BASE_MODE
            | RESCAN_BUFFER_HINTS_ENABLED_MODE
            | RESCAN_MAIN_ROLE_BASE_MODE
    )
}

fn read_repeat_restart_count(input: &mut impl Read) -> Result<u8, PluginError> {
    let mut count = [0];
    input.read_exact(&mut count)?;
    if count[0] > 2 {
        return Err(PluginError::Message(
            "invalid repeated fixture restart count",
        ));
    }
    Ok(count[0])
}

// This real process-boundary decision emits exactly two actual host callbacks;
// the host cannot obtain either request by inventing a parent-side ticket.
fn repeat_restart_boundary(count: &AtomicU8, end: i64) -> bool {
    let previous = count.load(Ordering::Relaxed);
    if !matches!((previous, end), (0, 10..) | (1, 30..)) {
        return false;
    }
    count
        .compare_exchange(previous, previous + 1, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

// The 2048-byte stereo ring belongs to this native DSP instance. Latency is
// zero: a tap is audible history, not a delay for the host to compensate.
struct FiniteEcho {
    ring: [[f32; 2]; ECHO_FRAMES],
    cursor: usize,
}

impl FiniteEcho {
    fn new() -> Self {
        Self { ring: [[0.0; 2]; ECHO_FRAMES], cursor: 0 }
    }

    fn process_frame(&mut self, current: [f32; 2]) -> [f32; 2] {
        let tap = self.ring[self.cursor];
        self.ring[self.cursor] = current;
        self.cursor = (self.cursor + 1) % ECHO_FRAMES;
        [current[0] + 0.5 * tap[0], current[1] + 0.5 * tap[1]]
    }

    fn reset(&mut self) {
        self.ring.fill([0.0; 2]);
        self.cursor = 0;
    }
}

/// Prepared PCM, mode-specific delay and independent transport qualification.
pub struct Processor<'a> {
    host: HostAudioProcessorHandle<'a>,
    shared: &'a Shared<'a>,
    sleep_probe: Option<sleep_probe::SleepProbe>,
    mix: Vec<[f32; 2]>,
    delay: Vec<[f32; 2]>,
    echo: Option<Box<FiniteEcho>>,
    cursor: usize,
    processed_frames: usize,
    timeline_steady_end: Option<u64>,
    mode: u8,
    gain: f32,
    sample_rate: u32,
    beat_reference: BeatReference,
}

impl PluginTailImpl for Processor<'_> {
    fn get(&self) -> TailLength {
        if self.shared.check_role(RoleRequirement::MainOrAudio).is_ok() {
            if let Some(tail) = self.sleep_probe.as_ref().and_then(sleep_probe::SleepProbe::declared_tail) {
                return tail;
            }
            TailLength::Finite(if self.mode == 12 { ECHO_FRAMES as u32 } else { self.delay.len() as u32 })
        }
        else { TailLength::Infinite }
    }
}

impl<'a> PluginAudioProcessor<'a, Shared<'a>, Main<'a>> for Processor<'a> {
    fn activate(
        host: HostAudioProcessorHandle<'a>,
        main: &Main<'a>,
        shared: &'a Shared<'a>,
        config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        shared.check_role(RoleRequirement::Main)?;
        if matches!(shared.mode.load(Ordering::Relaxed), 14 | 15 | TIMER_RETIREMENT_MODE) {
            // Registration runs through the actual plugin main callback, after
            // the normal restored-state/render-mode/activation path.
            shared.host.request_callback();
        }
        if config.max_frames_count == 0 || config.max_frames_count > 65_536 {
            return Err(PluginError::Message("fixture block extent"));
        }
        if shared.mode.load(Ordering::Relaxed)==10 {
            shared.emit_logs(c"log:activate")?;
            // Legal arbitrary-thread callbacks, joined before activation ends.
            // No process callback creates, joins or waits for this thread.
            std::thread::scope(|scope| {
                // PluginError may contain a non-Send erased error. Carry only
                // its owned message across the thread, then restore the error
                // on the activation thread without discarding the failure.
                scope.spawn(|| shared.emit_logs(c"log:background").map_err(|error| error.to_string()))
                    .join().map_err(|_|PluginError::Message("background logger panicked"))?
                    .map_err(|message|PluginError::Error(Box::new(std::io::Error::other(message))))
            })?;
        }
        shared.configured_latency.store(shared.next_activation_delay_frames(), Ordering::Relaxed);
        if shared.mode.load(Ordering::Relaxed) == 7 {
            main.1.get_extension::<HostLatency>()
                .ok_or(PluginError::Message("host latency extension unavailable"))?
                .changed(&main.1);
        }
        shared.active.store(true, Ordering::Relaxed);
        Ok(Self {
            shared,
            host,
            sleep_probe: sleep_probe::SleepProbe::new(shared.mode.load(Ordering::Relaxed)),
            sample_rate: config.sample_rate as u32,
            beat_reference: main.3.get().unwrap_or(BeatReference::DEFAULT),
            mix: vec![[0.0; 2]; config.max_frames_count as usize],
            delay: vec![[0.0; 2]; shared.delay_frames()],
            echo: (shared.mode.load(Ordering::Relaxed) == 12).then(|| Box::new(FiniteEcho::new())),
            cursor: 0,
            processed_frames: 0,
            timeline_steady_end: None,
            mode: shared.mode.load(Ordering::Relaxed),
            gain: f32::from_bits(shared.gain.load(Ordering::Relaxed))
                * if shared.mode.load(Ordering::Relaxed) == 3 && shared.render_mode.load(Ordering::Relaxed) == 1 { 1.5 } else { 1.0 },
        })
    }

    fn deactivate(self, _main: &Main<'a>) {
        let _ = self.shared.check_role(RoleRequirement::Main);
        self.shared.active.store(false, Ordering::Relaxed);
        if matches!(
            self.mode,
            SURROUND_RESCAN_BASE
                | RESCAN_INPUT_SET_BASE_MODE
                | RESCAN_INPUT_SET_EXTENDED_MODE
                | RESCAN_BUFFER_HINTS_BASE_MODE
                | RESCAN_BUFFER_HINTS_ENABLED_MODE
                | RESCAN_MAIN_ROLE_BASE_MODE
        ) && self.shared.restart_seen.load(Ordering::Relaxed)
        {
            self.shared.host.request_callback();
        }
        if self.mode == 19 && self.shared.restart_seen.load(Ordering::Relaxed) {
            // The completed old block stays mono. Change native port 11 to
            // stereo only after processing has stopped and activation ended.
            self.shared.mode.store(0, Ordering::Relaxed);
        }
        let next_port_mode = match self.mode {
            RESTART_MONO_OUTPUT_MODE => Some(RESTART_STEREO_OUTPUT_MODE),
            RESTART_STEREO_OUTPUT_MODE => Some(RESTART_MONO_OUTPUT_MODE),
            RESTART_OUTPUT_SET_BASE_MODE => Some(RESTART_OUTPUT_SET_EXTENDED_MODE),
            RESTART_OUTPUT_SET_EXTENDED_MODE => Some(RESTART_OUTPUT_SET_BASE_MODE),
            RESTART_REMOVE_ROUTED_OUTPUT_MODE => Some(0),
            RESTART_INPUT_SET_BASE_MODE => Some(RESTART_INPUT_SET_EXTENDED_MODE),
            RESTART_INPUT_SET_EXTENDED_MODE => Some(RESTART_INPUT_SET_BASE_MODE),
            RESTART_REMOVE_ROUTED_INPUT_MODE => Some(WITHOUT_ROUTED_INPUT_MODE),
            _ => None,
        };
        if let Some(next) = next_port_mode
            && self.shared.restart_seen.swap(false, Ordering::Relaxed)
        {
            self.shared.mode.store(next, Ordering::Relaxed);
        }
        if matches!(self.mode, 20..=22) && self.shared.restart_seen.load(Ordering::Relaxed) {
            // Each saved mode fully describes the next inactive port shape.
            // 20 is a one-shot Stereo->Mono; 21/22 keep alternating after
            // separate successful activations of the same native instance.
            self.shared.mode.store(
                match self.mode {
                    20 => 17,
                    21 => 22,
                    _ => 21,
                },
                Ordering::Relaxed,
            );
            if self.mode != 20 {
                self.shared.restart_seen.store(false, Ordering::Relaxed);
            }
        }
    }

    fn reset(&mut self) {
        let _ = self.shared.check_role(RoleRequirement::Audio);
        self.delay.fill([0.0; 2]);
        self.cursor = 0;
        self.processed_frames = 0;
        if let Some(echo) = self.echo.as_mut() { echo.reset(); }
        if let Some(probe) = &mut self.sleep_probe {
            probe.reset();
        }
    }

    fn start_processing(&mut self) -> Result<(), PluginError> {
        self.shared.check_role(RoleRequirement::Audio)?;
        if let Some(probe) = &mut self.sleep_probe {
            probe.start()?;
        }
        Ok(())
    }

    fn stop_processing(&mut self) {
        let _ = self.shared.check_role(RoleRequirement::Audio);
        if let Some(probe) = &mut self.sleep_probe {
            probe.stop(self.shared);
        }
    }

    fn process(
        &mut self,
        process: Process,
        mut audio: Audio,
        events: Events,
    ) -> Result<ProcessStatus, PluginError> {
        self.shared.check_role(RoleRequirement::Audio)?;
        if surround_rescan_mode(self.mode) {
            process_surround_rescan(&mut audio, self.mode == SURROUND_RESCAN_EXTENDED)?;
            if self.mode == SURROUND_RESCAN_BASE
                && !self.shared.restart_seen.swap(true, Ordering::Relaxed)
            {
                self.shared.host.request_restart();
            }
            return Ok(ProcessStatus::Continue);
        }
        if let Some(probe) = &mut self.sleep_probe {
            return probe.process(audio, &mut self.mix, &mut self.host);
        }
        if self.mode==10 { self.shared.emit_logs(c"log:process")?; }
        if matches!(self.mode, RESCAN_PORT_NAMES_MODE | RESCAN_OUTPUT_NAMES_MODE) {
            let _ = self.shared.port_name_phase.compare_exchange(
                0,
                1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        self.shared.host.request_callback();
        let frames = audio.frames_count() as usize;
        if matches!(self.mode, 6..=9 | 13 | 16 | 25 | STEP_METER_MODE) {
            let steady_start = process.steady_time.ok_or(PluginError::Message("missing steady clock"))?;
            if self.timeline_steady_end.is_some_and(|end| steady_start != end) {
                return Err(PluginError::Message("noncontiguous steady clock"));
            }
            self.timeline_steady_end = Some(
                steady_start.checked_add(frames as u64)
                    .ok_or(PluginError::Message("steady clock overflow"))?
            );
        }
        let step_tempo = matches!(self.mode, 25 | STEP_METER_MODE)
            .then(|| StepTempoWindow::read(process, &events, self.sample_rate, frames, self.mode == STEP_METER_MODE))
            .transpose()?;
        // New state 6 is an independent ABI oracle. Other states retain their
        // original PCM, ports and mode-specific lifecycle requirements.
        let meter = if self.mode == 16 {
            Some(meter_transport(process.transport.ok_or(PluginError::Message("missing mode16 transport"))?, self.sample_rate, frames)?)
        } else { None };
        let timeline_start = if let Some((sample, _, _)) = meter { Some(sample)
        } else if (6..=9).contains(&self.mode) || self.mode == 13 {
            let transport = process.transport.ok_or(PluginError::Message("missing timeline transport"))?;
            let cycle = self.mode == 6 && transport.flags.contains(TransportFlags::IS_LOOP_ACTIVE);
            let non_timeline = TransportFlags::IS_PLAYING
                | if cycle { TransportFlags::IS_LOOP_ACTIVE } else { TransportFlags::empty() };
            let seconds_bounds = [transport.loop_start_seconds.to_bits(), transport.loop_end_seconds.to_bits()];
            if transport.flags & !non_timeline != TransportFlags::HAS_SECONDS_TIMELINE
                || transport.header.time() != 0
                || transport.song_pos_beats.to_bits() != 0
                || transport.tempo != 0.0 || transport.tempo_inc != 0.0
                || transport.time_signature_numerator != 0 || transport.time_signature_denominator != 0
                || transport.loop_start_beats.to_bits() != 0 || transport.loop_end_beats.to_bits() != 0
                || if cycle {
                    let block_start = transport.song_pos_seconds.to_bits();
                    seconds_bounds[0] < 0 || seconds_bounds[1] <= seconds_bounds[0]
                        || block_start < seconds_bounds[0] || block_start >= seconds_bounds[1]
                } else {
                    seconds_bounds != [0, 0]
                }
                || transport.bar_start.to_bits() != 0 || transport.bar_number != 0
            { return Err(PluginError::Message("unavailable transport facts advertised")); }
            // Decode the ABI fixed-point seconds independently. 44.1/48 kHz
            // samples are recoverable exactly to the nearest integer sample.
            let scaled = i128::from(transport.song_pos_seconds.to_bits()) * i128::from(self.sample_rate);
            let factor = 1_i128 << 31;
            let samples = scaled / factor + if (scaled % factor).abs() * 2 >= factor { scaled.signum() } else { 0 };
            Some(i64::try_from(samples).map_err(|_| PluginError::Message("transport sample overflow"))?)
        } else if self.mode == 11 {
            // Some carries exact beats and its explicit tempo; None remains
            // seconds-only. Bar/meter/loop/playing facts are never inferred.
            let transport =
                process.transport.ok_or(PluginError::Message("missing musical transport"))?;
            let scaled =
                i128::from(transport.song_pos_seconds.to_bits()) * i128::from(self.sample_rate);
            let factor = 1_i128 << 31;
            let samples = scaled / factor
                + if (scaled % factor).abs() * 2 >= factor {
                    scaled.signum()
                } else {
                    0
                };
            let sample = i64::try_from(samples)
                .map_err(|_| PluginError::Message("musical transport sample overflow"))?;
            let has_music = transport.flags.contains(TransportFlags::HAS_TEMPO);
            let expected_flags = TransportFlags::HAS_SECONDS_TIMELINE
                | if has_music {
                    TransportFlags::HAS_TEMPO | TransportFlags::HAS_BEATS_TIMELINE
                } else {
                    TransportFlags::empty()
                };
            let expected_beats = if has_music {
                self.beat_reference.ticks(sample, self.sample_rate)?
            } else {
                0
            };
            if transport.flags & !TransportFlags::IS_PLAYING != expected_flags
                || transport.header.time() != 0
                || process.steady_time.is_some()
                || transport.song_pos_beats.to_bits() != expected_beats
                || transport.tempo
                    != if has_music {
                        self.beat_reference.tempo()
                    } else {
                        0.0
                    }
                || transport.tempo_inc != 0.0
                || transport.bar_start.to_bits() != 0
                || transport.bar_number != 0
                || transport.time_signature_numerator != 0
                || transport.time_signature_denominator != 0
                || transport.loop_start_beats.to_bits() != 0
                || transport.loop_end_beats.to_bits() != 0
                || transport.loop_start_seconds.to_bits() != 0
                || transport.loop_end_seconds.to_bits() != 0
            {
                return Err(PluginError::Message("invalid musical transport facts"));
            }
            Some(sample)
        } else { None };
        let mix = self
            .mix
            .get_mut(..frames)
            .ok_or(PluginError::Message("block exceeds prepared capacity"))?;
        mix.fill([0.0; 2]);
        let expected_input_count = match self.mode {
            RESTART_INPUT_SET_BASE_MODE
            | RESTART_REMOVE_ROUTED_INPUT_MODE
            | RESCAN_INPUT_SET_BASE_MODE => Some(3),
            WITHOUT_ROUTED_INPUT_MODE => Some(2),
            RESTART_INPUT_SET_EXTENDED_MODE | RESCAN_INPUT_SET_EXTENDED_MODE => Some(4),
            _ => None,
        };
        if expected_input_count.is_some_and(|count| audio.input_ports().count() != count) {
            return Err(PluginError::Message("fixture input roster length mismatch"));
        }
        for (port_index, port) in audio.input_ports().enumerate() {
            let weight = match (self.mode, port_index) {
                (_, 0) => 2.0,
                (1, 1) => 5.0,
                (_, 2) if self.mode != 1 => 5.0,
                _ => 3.0,
            };
            let channels =
                port.channels()?.into_f32().ok_or(PluginError::Message("f32 input required"))?;
            if matches!(self.mode, 17..=24) {
                let expected = if (matches!(self.mode, 17 | 19 | 22 | 23) && port_index == 1)
                    || (matches!(self.mode, 18 | 24) && matches!(port_index, 0 | 2))
                {
                    1
                } else {
                    2
                };
                if channels.iter().count() != expected {
                    return Err(PluginError::Message("mixed fixture input width mismatch"));
                }
            }
            if expected_input_count.is_some() {
                let expected = if extended_input_set(self.mode) && port_index == 1 {
                    1
                } else {
                    2
                };
                if channels.iter().count() != expected {
                    return Err(PluginError::Message("fixture input roster width mismatch"));
                }
            }
            for (channel, samples) in channels.iter().enumerate() {
                for (target, source) in mix.iter_mut().zip(samples.iter()) {
                    target[channel] += source * weight;
                }
            }
        }
        for (index, frame) in mix.iter_mut().enumerate() {
            let tag = if let Some(start) = timeline_start.filter(|_| self.mode == 6) {
                let sample = start.checked_add(index as i64).ok_or(PluginError::Message("transport sample overflow"))?;
                (sample % 251) as f32 / 1024.0 + if process.transport.is_some_and(|t| t.flags.contains(TransportFlags::IS_LOOP_ACTIVE)) { 0.25 } else { 0.0 }
            } else { 0.0 };
            let gain = if let Some(window) = &step_tempo {
                self.gain + ((window.start + index as i64) % 251) as f32 / 1024.0
                    + window.tempo_at(index) / 1024.0 + if window.cycle { 0.25 } else { 0.0 } + 0.125
            } else if matches!(self.mode, 11 | 16) {
                let start = timeline_start.ok_or(PluginError::Message("missing tempo timeline"))?;
                let sample = start.checked_add(index as i64).ok_or(PluginError::Message("tempo sample overflow"))?;
                let tempo = process.transport.ok_or(PluginError::Message("missing tempo"))?.tempo as f32;
                let meter_tag = if let Some((start, bar, signature)) = meter {
                    meter_oracle::pcm_tag(start, sample, self.sample_rate, bar, signature)
                        .ok_or(PluginError::Message("mode16 meter PCM extent"))?
                } else { 0.0 };
                self.gain + (sample % 251) as f32 / 1024.0 + tempo / 1024.0 + meter_tag
            } else if timeline_start.is_some() { self.gain + tag } else { self.gain };
            // Native Playing must affect PCM, so merely accepting the flag cannot pass the oracle.
            let gain = if self.mode == RESCAN_BUFFER_HINTS_ENABLED_MODE {
                gain * 0.5
            } else {
                gain
            };
            let gain = gain + if matches!(self.mode, 6 | 11 | 16)
                && process.transport.is_some_and(|t| t.flags.contains(TransportFlags::IS_PLAYING)) {
                0.125
            } else { 0.0 };
            if let Some(echo) = self.echo.as_mut() {
                *frame = echo.process_frame([frame[0] * gain, frame[1] * gain]);
            } else {
                // Original modes retain their exact delay path. Mode12's
                // latency0 never indexes or takes modulo an empty delay Vec.
                let delayed = self.delay[self.cursor];
                self.delay[self.cursor] = [frame[0] * gain, frame[1] * gain];
                *frame = delayed;
                self.cursor = (self.cursor + 1) % self.delay.len();
            }
        }
        let mut output =
            audio.output_ports().next().ok_or(PluginError::Message("missing output"))?;
        let mut channels = output
            .channels()?
            .into_f32()
            .ok_or(PluginError::Message("f32 output required"))?;
        for (channel, samples) in channels.iter_mut().enumerate() {
            for (target, frame) in samples.iter_mut().zip(mix.iter()) {
                *target = frame[channel];
            }
        }
        if matches!(
            self.mode,
            MIXED_OUTPUT_MODE | RESTART_MONO_OUTPUT_MODE | RESTART_OUTPUT_SET_EXTENDED_MODE
        ) {
            let mut auxiliary =
                audio.output_port(1).ok_or(PluginError::Message("missing Mono output"))?;
            let channels = auxiliary
                .channels()?
                .into_f32()
                .ok_or(PluginError::Message("Mono output requires f32"))?;
            let mut channels = channels.into_iter();
            let mono = channels.next().ok_or(PluginError::Message("missing Mono lane"))?;
            if channels.next().is_some() {
                return Err(PluginError::Message("Mono output has an extra lane"));
            }
            for (sample, frame) in mono.iter_mut().zip(mix.iter()) {
                *sample = if self.mode == RESTART_OUTPUT_SET_EXTENDED_MODE {
                    // Port 7 takes the former native index of routed port 11.
                    -0.75
                } else {
                    frame[0] - frame[1]
                };
            }
        }
        if matches!(
            self.mode,
            RESTART_STEREO_OUTPUT_MODE
                | RESTART_OUTPUT_SET_BASE_MODE
                | RESTART_OUTPUT_SET_EXTENDED_MODE
                | RESTART_REMOVE_ROUTED_OUTPUT_MODE
                | RESCAN_PORT_NAMES_MODE
                | RESCAN_OUTPUT_NAMES_MODE
                | STATIC_OUTPUT_NAMES_MODE
        ) {
            let extended = self.mode == RESTART_OUTPUT_SET_EXTENDED_MODE;
            if self.mode == RESTART_OUTPUT_SET_BASE_MODE && audio.output_port(2).is_some() {
                return Err(PluginError::Message(
                    "removed auxiliary output still present",
                ));
            }
            let index = if extended { 2 } else { 1 };
            let mut auxiliary =
                audio.output_port(index).ok_or(PluginError::Message("missing Stereo output"))?;
            let channels = auxiliary
                .channels()?
                .into_f32()
                .ok_or(PluginError::Message("Stereo output requires f32"))?;
            let mut channels = channels.into_iter();
            let left = channels.next().ok_or(PluginError::Message("missing left output lane"))?;
            let right = channels.next().ok_or(PluginError::Message("missing right output lane"))?;
            if channels.next().is_some() {
                return Err(PluginError::Message("Stereo output has extra lanes"));
            }
            for ((left, right), frame) in left.iter_mut().zip(right.iter_mut()).zip(mix.iter()) {
                if extended {
                    *left = frame[1];
                    *right = frame[0];
                } else {
                    *left = frame[0];
                    *right = frame[1];
                }
            }
        }
        if (7..=9).contains(&self.mode) && timeline_start.is_some_and(|start| start.saturating_add(frames as i64) > 9)
            && !self.shared.restart_seen.swap(true, Ordering::Relaxed)
        {
            // Core request_restart is thread-safe. This completed process block
            // remains valid under the current active delay until the host stops,
            // deactivates and activates at a later legal boundary.
            self.shared.host.request_restart();
        }
        if self.mode == 13
            && timeline_start.is_some_and(|start| {
                repeat_restart_boundary(
                    &self.shared.repeat_restart_count,
                    start.saturating_add(frames as i64),
                )
            })
        {
            self.shared.host.request_restart();
        }
        if topology_restart(self.mode) {
            self.processed_frames = self.processed_frames.saturating_add(frames);
            let threshold = self.shared.restart_after_frames.load(Ordering::Relaxed) as usize;
            if self.processed_frames > threshold && !self.shared.restart_seen.swap(true, Ordering::Relaxed)
            {
                self.shared.host.request_restart();
            }
        }
        Ok(ProcessStatus::Continue)
    }
}

fn process_surround_rescan(audio: &mut Audio, extended: bool) -> Result<(), PluginError> {
    let fail = || PluginError::Message("invalid surround rescan buffers");
    let sidechain_index = if extended { 2 } else { 1 };
    if audio.input_port_count() != sidechain_index + 2 || audio.output_port_count() != 1 {
        return Err(fail());
    }
    let sidechain = audio.input_port(sidechain_index).ok_or_else(fail)?;
    let sidechain = sidechain.channels()?.into_f32().ok_or_else(fail)?;
    let routed_sample = *sidechain.iter().next().and_then(|lane| lane.first()).ok_or_else(fail)?;
    let mut main = audio.port_pair(0).ok_or_else(fail)?;
    let mut channels = main.channels()?.into_f32().ok_or_else(fail)?;
    if channels.channel_pair_count() != SURROUND_ORDER.len() {
        return Err(fail());
    }
    for (index, pair) in channels.iter_mut().enumerate() {
        let ChannelPair::InputOutput(input, output) = pair else {
            return Err(fail());
        };
        let gain = (index + 1) as f32;
        for (source, target) in input.iter().zip(output) {
            *target = *source * gain + routed_sample;
        }
    }
    Ok(())
}

clack_export_entry!(SinglePluginEntry<SidechainFixture>);

#[cfg(test)]
mod role_contract_tests {
    use super::RoleRequirement;

    #[test]
    fn role_requirements_verify_physical_main_and_symbolic_audio() {
        // Columns are Main, Audio, MainOrAudio. Both audio identities are
        // legal, but a mismatching main claim and neither role are rejected.
        let cases = [
            (false, Some(false), Some(false), [false, false, false]),
            (false, Some(false), Some(true),  [false, true, true]),
            (false, Some(false), None,        [false, false, false]),
            (false, Some(true),  Some(false), [false, false, false]),
            (false, Some(true),  Some(true),  [false, false, false]),
            (false, Some(true),  None,        [false, false, false]),
            (false, None,        Some(false), [false, false, false]),
            (false, None,        Some(true),  [false, false, false]),
            (false, None,        None,        [false, false, false]),
            (true,  Some(false), Some(false), [false, false, false]),
            (true,  Some(false), Some(true),  [false, false, false]),
            (true,  Some(false), None,        [false, false, false]),
            (true,  Some(true),  Some(false), [true, false, true]),
            (true,  Some(true),  Some(true),  [true, true, true]),
            (true,  Some(true),  None,        [true, false, true]),
            (true,  None,        Some(false), [false, false, false]),
            (true,  None,        Some(true),  [false, false, false]),
            (true,  None,        None,        [false, false, false]),
        ];
        let requirements = [RoleRequirement::Main, RoleRequirement::Audio, RoleRequirement::MainOrAudio];
        for (on_initial_main, main, audio, expected) in cases {
            for (requirement, expected) in requirements.into_iter().zip(expected) {
                assert_eq!(requirement.accepts(main, audio, on_initial_main), expected,
                    "{requirement:?}: main={main:?}, audio={audio:?}, actual_initial_main={on_initial_main}");
            }
        }
    }
}


#[cfg(test)]
mod finite_echo_tests {
    use super::{configuration_gain, FiniteEcho, ECHO_FRAMES};

    #[test]
    fn impulse_has_immediate_dry_signal_and_exact_finite_tap_across_blocks() {
        let mut echo = FiniteEcho::new();
        let mut frame = 0;
        // Unequal blocks cross both the tap and ring wrap boundaries. The
        // expected impulse response is independent of the ring implementation.
        for block in [127, 130, 19, 257] {
            for _ in 0..block {
                let input = if frame == 0 { [1.0, -0.5] } else { [0.0; 2] };
                let expected = match frame {
                    0 => [1.0, -0.5],
                    ECHO_FRAMES => [0.5, -0.25],
                    _ => [0.0; 2],
                };
                assert_eq!(echo.process_frame(input), expected, "public frame {frame}");
                frame += 1;
            }
        }
    }

    #[test]
    fn configuration_restore_is_cold_and_reset_discards_live_history() {
        let mut bytes = [12, 0, 0, 0, 0];
        bytes[1..].copy_from_slice(&0.5_f32.to_le_bytes());
        let gain = configuration_gain(bytes).expect("actual load header accepts mode12");
        assert_eq!(gain, 0.5);
        let mut live = FiniteEcho::new();
        for _ in 0..ECHO_FRAMES {
            assert_eq!(live.process_frame([2.0 * gain, -gain]), [1.0, -0.5]);
        }
        // Configuration contains only these same five bytes; restoring it
        // constructs a fresh ring, not an exact-history checkpoint.
        assert_eq!(configuration_gain(bytes).unwrap(), gain);
        let mut restored = FiniteEcho::new();
        assert_eq!(live.process_frame([0.0; 2]), [0.5, -0.25]);
        assert_eq!(restored.process_frame([0.0; 2]), [0.0; 2]);
        live.reset();
        for _ in 0..=ECHO_FRAMES {
            assert_eq!(live.process_frame([0.0; 2]), [0.0; 2]);
        }
        bytes[0] = 16;
        assert_eq!(configuration_gain(bytes).unwrap(), 0.5);
        bytes[0] = u8::MAX;
        assert!(configuration_gain(bytes).is_err());
    }
}


#[cfg(test)]
mod repeat_restart_tests {
    use super::*;

    #[test]
    fn repeated_restart_configuration_is_bounded_and_requires_its_sixth_byte() {
        let mut header = [13, 0, 0, 0, 0];
        header[1..].copy_from_slice(&0.5_f32.to_le_bytes());
        assert_eq!(configuration_gain(header).unwrap(), 0.5);
        for expected in 0..=2 {
            assert_eq!(
                read_repeat_restart_count(&mut &[expected][..]).unwrap(),
                expected
            );
        }
        assert!(read_repeat_restart_count(&mut &[][..]).is_err());
        assert!(read_repeat_restart_count(&mut &[3][..]).is_err());
        header[0] = 16;
        assert_eq!(configuration_gain(header).unwrap(), 0.5);
        header[0] = 19;
        assert_eq!(configuration_gain(header).unwrap(), 0.5);
        header[0] = 20;
        assert_eq!(configuration_gain(header).unwrap(), 0.5);
        for mode in [21, 22, 23, 24, 25] {
            header[0] = mode;
            assert_eq!(configuration_gain(header).unwrap(), 0.5);
        }
        header[0] = u8::MAX;
        assert!(configuration_gain(header).is_err());
    }

    #[test]
    fn real_process_boundary_decision_requests_only_two_distinct_generations() {
        let count = AtomicU8::new(0);
        assert!(!repeat_restart_boundary(&count, 9));
        assert!(repeat_restart_boundary(&count, 10));
        assert_eq!(count.load(Ordering::Relaxed), 1);
        for end in [10, 11, 29] {
            assert!(!repeat_restart_boundary(&count, end));
        }
        assert!(repeat_restart_boundary(&count, 30));
        assert_eq!(count.load(Ordering::Relaxed), 2);
        for end in [30, 31, i64::MAX] {
            assert!(!repeat_restart_boundary(&count, end));
        }
    }
}

#[cfg(test)]
mod beat_reference_tests {
    use super::*;

    fn bytes(reference: BeatReference) -> Vec<u8> {
        reference.fields().into_iter().flat_map(i64::to_le_bytes).collect()
    }

    #[test]
    fn mode11_reference_accepts_only_empty_or_exact_valid_payload() {
        assert_eq!(BeatReference::read_optional(&mut &[][..]).unwrap(), None);
        let valid = bytes(BeatReference::DEFAULT);
        assert_eq!(
            BeatReference::read_optional(&mut valid.as_slice()).unwrap(),
            Some(BeatReference::DEFAULT)
        );
        for length in 1..32 {
            assert!(BeatReference::read_optional(&mut &valid[..length]).is_err());
        }
        let mut extra = valid.clone();
        extra.push(0);
        assert!(BeatReference::read_optional(&mut extra.as_slice()).is_err());
        for index in 1..4 {
            for invalid in [0_i64, -1] {
                let mut invalid_bytes = valid.clone();
                invalid_bytes[index * 8..index * 8 + 8].copy_from_slice(&invalid.to_le_bytes());
                assert!(BeatReference::read_optional(&mut invalid_bytes.as_slice()).is_err());
            }
        }
    }

    #[test]
    fn mode11_reference_oracle_preserves_signed_large_origin_cancellation() {
        assert_eq!(BeatReference::DEFAULT.tempo(), 80.0);
        for rate in [44_100, 48_000] {
            for sample in [-(1_i64 << 47), 1_i64 << 47] {
                for offset in [-1, 1] {
                    let expected = BeatReference {
                        zero_numerator: sample - offset,
                        zero_denominator: i64::from(rate),
                        duration_numerator: 1,
                        duration_denominator: i64::from(rate),
                    };
                    assert_eq!(
                        expected.ticks(sample, rate).unwrap(),
                        offset * (1_i64 << 31)
                    );
                    assert!(expected.ticks(sample, 0).is_err());
                }
            }
        }
    }
}
