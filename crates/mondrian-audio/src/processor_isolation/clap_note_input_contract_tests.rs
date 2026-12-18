//! Owned raw ABI controls for negotiation and callback source/lifecycle only.
#![deny(unsafe_op_in_unsafe_fn)]
use super::super::clap_worker::{activate_clap, deactivate_clap};
use super::*;
use crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations;
use clack_extensions::state::PluginState;
use clap_sys::*;
use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;

const ID: &CStr = c"org.mondrian.owned.restored-note-ports";
static DESCRIPTOR: clap_plugin_descriptor = clap_plugin_descriptor {
    clap_version: clap_sys::version::CLAP_VERSION,
    id: ID.as_ptr(),
    name: c"Owned restored ports".as_ptr(),
    vendor: c"Mondrian".as_ptr(),
    url: c"".as_ptr(),
    manual_url: c"".as_ptr(),
    support_url: c"".as_ptr(),
    version: c"0".as_ptr(),
    description: c"ABI controls only".as_ptr(),
    features: ptr::null(),
};
struct Owned {
    plugin: clap_plugin,
    host: *const clap_host,
    mode: Cell<u8>,
    active: Cell<bool>,
    gets: Cell<u32>,
}
unsafe fn owned<'a>(plugin: *const clap_plugin) -> &'a Owned {
    // SAFETY: each callback/test borrows this exact Box from its live plugin.
    unsafe { &*((*plugin).plugin_data.cast::<Owned>()) }
}
unsafe fn host_ports(owner: &Owned) -> *const clap_host_note_ports {
    unsafe { (*owner.host).get_extension.unwrap()(owner.host, CLAP_EXT_NOTE_PORTS.as_ptr()) }.cast()
}
unsafe fn rescan(owner: &Owned, flags: u32) {
    let ports = unsafe { host_ports(owner) };
    if !ports.is_null() {
        unsafe { (*ports).rescan.unwrap()(owner.host, flags) };
    }
}
unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    unsafe { drop(Box::from_raw((*plugin).plugin_data.cast::<Owned>())) };
}
unsafe extern "C" fn activate(plugin: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    let owner = unsafe { owned(plugin) };
    owner.active.set(true);
    if owner.mode.get() == 9 {
        unsafe { rescan(owner, RESCAN_ALL) };
    }
    true
}
unsafe extern "C" fn deactivate(plugin: *const clap_plugin) {
    let owner = unsafe { owned(plugin) };
    owner.active.set(false);
    // Official ALL is legal inside the actual deactivate callback.
    unsafe { rescan(owner, 1) };
}
unsafe extern "C" fn start(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn stop(_: *const clap_plugin) {}
unsafe extern "C" fn reset(_: *const clap_plugin) {}
unsafe extern "C" fn process(_: *const clap_plugin, _: *const clap_process) -> clap_process_status {
    CLAP_PROCESS_ERROR
}
unsafe extern "C" fn on_main(_: *const clap_plugin) {}
unsafe extern "C" fn count(plugin: *const clap_plugin, input: bool) -> u32 {
    if !input {
        return 0;
    }
    match unsafe { owned(plugin) }.mode.get() {
        6 => 33,
        14 | 15 => 3,
        _ => 2,
    }
}
unsafe extern "C" fn get(
    plugin: *const clap_plugin,
    index: u32,
    input: bool,
    output: *mut clap_note_port_info,
) -> bool {
    let owner = unsafe { owned(plugin) };
    owner.gets.set(owner.gets.get() + 1);
    let mode = owner.mode.get();
    if !input || index >= unsafe { count(plugin, true) } || output.is_null() || mode == 5 {
        return false;
    }
    if owner.mode.get() == 8 {
        unsafe { rescan(owner, 2) };
    }
    if owner.mode.get() == 10 {
        unsafe { (*owner.host).request_restart.unwrap()(owner.host) };
    }
    let high = if mode == 1 { index == 0 } else { index == 1 };
    let mut raw = clap_note_port_info {
        id: if high { 0x8000_0017 } else { 0 },
        supported_dialects: if owner.mode.get() == 12
            || owner.mode.get() == 3 && index == 1
            || owner.mode.get() == 11 && index == 0
        {
            2
        } else {
            0x8000_0001
        },
        preferred_dialect: if owner.mode.get() == 2 && index == 1 {
            0x8000_0000
        } else if owner.mode.get() == 12 || owner.mode.get() == 11 && index == 0 {
            2
        } else {
            1
        },
        name: [0; 256],
    };
    match mode {
        4 => raw.id = 0,
        13 => {
            raw.supported_dialects |= MIDI1_DIALECT;
            raw.preferred_dialect = MIDI1_DIALECT;
        }
        14 | 15 if index == 0 => {
            raw.id = 42;
            let dialect = if mode == 14 {
                clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI_MPE as u32
            } else {
                NATIVE_CLAP_DIALECT
            };
            raw.supported_dialects = dialect;
            raw.preferred_dialect = dialect;
        }
        14 | 15 => raw.id = if index == 1 { 0 } else { 0x8000_0017 },
        16 => {
            raw.supported_dialects = MIDI1_DIALECT | MIDI2_DIALECT;
            raw.preferred_dialect = if index == 0 {
                MIDI2_DIALECT
            } else {
                MIDI1_DIALECT
            };
        }
        _ => {}
    }
    raw.name[0] = b'A' as c_char;
    unsafe { output.write(raw) };
    true
}
static PORTS: clap_plugin_note_ports =
    clap_plugin_note_ports { count: Some(count), get: Some(get) };
static NO_GET: clap_plugin_note_ports = clap_plugin_note_ports { count: Some(count), get: None };
unsafe extern "C" fn load(plugin: *const clap_plugin, input: *const clap_istream) -> bool {
    let mut mode = 0_u8;
    if unsafe { (*input).read.unwrap()(input, (&mut mode as *mut u8).cast(), 1) } != 1 {
        return false;
    }
    let owner = unsafe { owned(plugin) };
    owner.mode.set(mode);
    unsafe { rescan(owner, 1) }; // Legal state-load cohort, must survive until full scan.
    true
}
static STATE: clap_plugin_state = clap_plugin_state { save: None, load: Some(load) };
unsafe extern "C" fn extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_NOTE_PORTS {
        if unsafe { owned(plugin) }.mode.get() == 7 {
            (&NO_GET as *const clap_plugin_note_ports).cast()
        } else {
            (&PORTS as *const clap_plugin_note_ports).cast()
        }
    } else if id == CLAP_EXT_STATE {
        (&STATE as *const clap_plugin_state).cast()
    } else {
        ptr::null()
    }
}
unsafe extern "C" fn factory_count(_: *const clap_plugin_factory) -> u32 {
    1
}
unsafe extern "C" fn descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 {
        &DESCRIPTOR
    } else {
        ptr::null()
    }
}
unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    if host.is_null() || unsafe { CStr::from_ptr(id) } != ID {
        return ptr::null();
    }
    let mut owner = Box::new(Owned {
        plugin: clap_plugin {
            desc: &DESCRIPTOR,
            plugin_data: ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy),
            activate: Some(activate),
            deactivate: Some(deactivate),
            start_processing: Some(start),
            stop_processing: Some(stop),
            reset: Some(reset),
            process: Some(process),
            get_extension: Some(extension),
            on_main_thread: Some(on_main),
        },
        host,
        mode: Cell::new(0),
        active: Cell::new(false),
        gets: Cell::new(0),
    });
    owner.plugin.plugin_data = (&mut *owner as *mut Owned).cast();
    let plugin = &owner.plugin as *const clap_plugin;
    let _ = Box::into_raw(owner);
    plugin
}
static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(descriptor),
    create_plugin: Some(create),
};
unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn factory(id: *const c_char) -> *const c_void {
    if unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        (&FACTORY as *const clap_plugin_factory).cast()
    } else {
        ptr::null()
    }
}
static ENTRY: clap_plugin_entry = clap_plugin_entry {
    clap_version: clap_sys::version::CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(factory),
};

fn instance(notes: bool) -> PluginInstance<ClapHost> {
    // SAFETY: original owned static factory/callbacks remain live for this SDK entry.
    let entry =
        unsafe { PluginEntry::load_from_raw(&ENTRY, c"/owned/restored-note-ports") }.unwrap();
    let shared = if notes {
        ClapHostShared::new_with_note_input()
    } else {
        ClapHostShared::new()
    };
    let native_shared = shared.with_native_logs().unwrap();
    let info = HostInfo::new("Mondrian", "Mondrian", "https://example.invalid", "0").unwrap();
    PluginInstance::new(
        |_| native_shared,
        |shared| super::super::clap_main_services::ClapHostMainThread::new(shared),
        &entry,
        ID,
        &info,
    )
    .unwrap()
}
fn restore(instance: &mut PluginInstance<ClapHost>, mode: u8) {
    let handle = instance.plugin_handle();
    let extension = handle.get_extension::<PluginState>().unwrap();
    let bytes = [mode];
    let mut input = &bytes[..];
    extension.load(&handle, &mut input).unwrap();
}
fn ports(
    instance: &mut PluginInstance<ClapHost>,
) -> (*const clap_host, *const clap_host_note_ports) {
    // SAFETY: this private fixture belongs to this live SDK instance; pointers
    // are borrowed until the synchronous/scoped callback returns and joins.
    let owner = unsafe { owned(instance.plugin_handle().as_raw()) };
    (owner.host, unsafe { host_ports(owner) })
}

#[test]
fn actual_abi_restored_scan_keeps_unsigned_ids_indices_and_retires_only_exact_state_cohort() {
    let mut instance = instance(true);
    restore(&mut instance, 1);
    assert!(instance.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    assert_eq!(
        binding
            .contract
            .ports
            .iter()
            .map(|port| (port.native_id, port.native_index))
            .collect::<Vec<_>>(),
        [(0x8000_0017, 0), (0, 1)]
    );
    assert_eq!(
        binding.contract.ports[0].port_key,
        "clap.note-input.2147483671"
    );
    assert_eq!(
        binding.fingerprints[0].supported, 0x8000_0001,
        "unknown supported bits retained"
    );
    assert!(!instance.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
    let (host, raw) = ports(&mut instance);
    assert_eq!(
        unsafe { (*raw).supported_dialects.unwrap()(host) },
        SUPPORTED_DIALECTS
    );
    assert_eq!(binding.contract.limits, offered_limits());
}

#[test]
fn actual_abi_bad_ports_refuse_without_compressing_or_retiring_pending_source() {
    for mode in [2, 3, 4, 5, 6, 7, 8] {
        let mut instance = instance(true);
        restore(&mut instance, mode);
        assert!(
            scan(&mut instance, offered_limits(), true, false).is_err(),
            "mode {mode}"
        );
        assert!(instance.access_shared_handler(|shared| shared
            .services
            .note_ports
            .snapshot()
            .pending()));
        if mode == 6 || mode == 7 {
            assert_eq!(
                unsafe { owned(instance.plugin_handle().as_raw()) }.gets.get(),
                0,
                "invalid count/missing getter precedes every native get"
            );
        }
    }
}

#[test]
fn note_only_native_input_retires_after_off_without_switching_dialect() {
    let mut actual = instance(true);
    restore(&mut actual, 11);
    let binding = scan(&mut actual, offered_limits(), true, true).unwrap();
    assert_eq!(
        binding.contract.ports[0].completion,
        AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    assert_eq!(
        binding.contract.ports[1].completion,
        AudioNoteCompletionPolicy::SuccessfulOffBlock
    );
    assert_eq!(binding.ports().routes[1].dialect, ClapNoteDialect::Native);
    assert_eq!(binding.contract.limits.output_ends, 0);
    assert_eq!(binding.contract.limits.live_voices, 0);
    assert!(validate_clap_completion(&binding.contract, false).is_err());

    let mut restored = instance(true);
    restore(&mut restored, 11);
    negotiate_restored(&mut restored, &binding.contract, true).unwrap();
}

#[test]
fn actual_abi_mixed_input_dialects_keep_the_original_native_port_index() {
    let mut instance = instance(true);
    restore(&mut instance, 11);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    let [midi, native] = binding.contract.ports.as_slice() else {
        panic!("both supported note inputs should be admitted");
    };
    assert_eq!((midi.native_id, midi.native_index), (0, 0));
    assert_eq!(
        midi.completion,
        AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    assert_eq!((native.native_id, native.native_index), (0x8000_0017, 1));
    assert_eq!(native.completion, AudioNoteCompletionPolicy::NativeEnd);
    assert_eq!(native.port_key, "clap.note-input.2147483671");
    assert_eq!(binding.contract.limits, offered_limits());

    let mut restored = self::instance(true);
    restore(&mut restored, 11);
    negotiate_restored(&mut restored, &binding.contract, false).unwrap();

    assert_no_host_allocations(|| revalidate_note_inputs(&mut restored, &binding, false, None))
        .unwrap();
    restore(&mut restored, 1);
    assert!(revalidate_note_inputs(&mut restored, &binding, false, None).is_err());
    assert!(restored.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
}

#[test]
fn actual_abi_midi_only_ports_admit_note_pairs_without_note_end_capacity() {
    let mut instance = instance(true);
    restore(&mut instance, 12);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    assert_eq!(binding.contract.ports.len(), 2);
    assert_eq!(
        binding.contract.ports[0].completion,
        AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    assert_eq!(binding.contract.limits.output_ends, 0);
    assert_eq!(binding.contract.limits.live_voices, 0);
    assert_eq!(binding.contract.ports[1].native_index, 1);
    let mut restored = self::instance(true);
    restore(&mut restored, 12);
    negotiate_restored(&mut restored, &binding.contract, false).unwrap();
}

#[test]
fn actual_abi_raw_note_ports_follow_their_individual_preferences() {
    let mut instance = instance(true);
    restore(&mut instance, 16);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    assert_eq!(
        binding.ports().routes,
        &[
            ClapNoteRoute { index: 0, dialect: ClapNoteDialect::Midi2 },
            ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Midi1 },
        ]
    );
    assert_eq!(
        binding.contract.ports[0].completion,
        AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock
    );
    assert_eq!(
        binding.contract.ports[1].completion,
        AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    assert_eq!(binding.contract.limits.output_ends, 0);

    let mut restored = self::instance(true);
    restore(&mut restored, 16);
    let restored = negotiate_restored(&mut restored, &binding.contract, false).unwrap();
    assert_eq!(restored.ports().routes, binding.ports().routes);
}

#[test]
fn actual_restored_permutation_keeps_prepared_slots_and_consumes_the_scan() {
    let mut instance = instance(true);
    let original = scan(&mut instance, offered_limits(), true, false).unwrap();
    restore(&mut instance, 1);
    let restored = negotiate_restored(&mut instance, &original.contract, false).unwrap();
    assert_eq!(restored.contract, original.contract);
    assert_eq!(
        restored.ports().routes.iter().map(|route| route.index).collect::<Vec<_>>(),
        [1, 0]
    );
    assert!(!instance.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
    assert_no_host_allocations(|| revalidate_note_inputs(&mut instance, &restored, false, None))
        .unwrap();

    restore(&mut instance, 11);
    assert!(negotiate_restored(&mut instance, &original.contract, false).is_err());
    assert!(instance.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
}

#[test]
fn actual_abi_names_preserve_identity_and_all_is_legal_only_after_actual_deactivation() {
    let mut instance = instance(true);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    let (processor, _) = activate_clap(
        &mut instance,
        note_scan_audio_configuration(),
        0,
        "Note callback test",
    )
    .unwrap();
    let (host, raw) = ports(&mut instance);
    unsafe { (*raw).rescan.unwrap()(host, 2) };
    assert_no_host_allocations(|| service_names(&mut instance, &binding, None)).unwrap();
    assert_eq!(binding.contract.ports[0].native_id, 0);
    drop(processor); // No processing was started.
    deactivate_clap(&mut instance).unwrap(); // Native callback records legal ALL.
    assert_eq!(
        instance.access_shared_handler(|shared| shared.services.note_ports.snapshot().flags()),
        1
    );
    assert_no_host_allocations(|| revalidate_note_inputs(&mut instance, &binding, false, None))
        .unwrap();
    assert!(!instance.access_shared_handler(|shared| shared
        .services
        .note_ports
        .snapshot()
        .pending()));
}

fn note_scan_audio_configuration() -> clack_host::prelude::PluginAudioConfiguration {
    clack_host::prelude::PluginAudioConfiguration {
        sample_rate: 48_000.0,
        min_frames_count: 1,
        max_frames_count: 4,
    }
}

#[test]
fn actual_abi_full_note_rescan_during_activation_is_refused() {
    let mut instance = instance(true);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    unsafe { owned(instance.plugin_handle().as_raw()) }.mode.set(9);
    let (processor, _) = activate_clap(
        &mut instance,
        note_scan_audio_configuration(),
        0,
        "Note activation test",
    )
    .unwrap();
    assert!(service_names(&mut instance, &binding, None).is_err());
    drop(processor);
    deactivate_clap(&mut instance).unwrap();
}

#[test]
fn actual_abi_retained_note_scan_requires_inactive_same_topology_and_exact_restart() {
    for (mode, accepted, new_restart, indices) in [
        (0, true, false, [0, 1]),
        (1, true, false, [1, 0]),
        (11, false, false, [0, 1]),
        (13, false, false, [0, 1]),
        (14, true, false, [1, 2]),
        (15, false, false, [0, 1]),
        (10, false, true, [0, 1]),
    ] {
        let mut instance = instance(true);
        let mut binding = scan(&mut instance, offered_limits(), true, false).unwrap();
        let (processor, _) = activate_clap(
            &mut instance,
            note_scan_audio_configuration(),
            0,
            "Note restart test",
        )
        .unwrap();
        let (host, _) = ports(&mut instance);
        unsafe { (*host).request_restart.unwrap()(host) };
        let restart = instance.access_shared_handler(|host| host.control.restart_cohort());
        assert!(restart.pending());
        let request = super::super::NativeConfigurationControlRequest {
            expected_cohort: super::super::NativeRequestCohort {
                request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
                serial: restart.serial(),
            },
            control_token: std::num::NonZeroU64::MIN,
            canonical_constant_values: &[],
            configuration_limit_bytes: 0,
            control_buffer_grant_bytes: 0,
        };
        assert!(
            revalidate_retained_note_inputs(&mut instance, &mut binding, restart, &request)
                .is_err()
        );
        drop(processor);
        deactivate_clap(&mut instance).unwrap();
        unsafe { owned(instance.plugin_handle().as_raw()) }.mode.set(mode);
        assert!(revalidate_note_inputs(&mut instance, &binding, false, None).is_err());
        assert_no_host_allocations(|| service_names(&mut instance, &binding, None)).unwrap();
        assert!(instance.access_shared_handler(|host| host
            .services
            .note_ports
            .snapshot()
            .pending()));
        let observed =
            revalidate_retained_note_inputs(&mut instance, &mut binding, restart, &request);
        if new_restart {
            assert!(observed.is_err());
        } else {
            let replacement = observed.unwrap();
            assert_eq!(replacement.is_none(), accepted);
            if mode == 13 {
                let proposal = replacement.as_ref().unwrap();
                assert!(proposal
                    .ports()
                    .all(|port| { port.channel_input == crate::AudioChannelInput::Midi1 }));
            }
            if mode == 15 {
                let proposal = replacement.unwrap();
                assert_eq!(proposal.observed_cohort, request.expected_cohort);
                assert_eq!(
                    proposal.ports().map(|port| port.native_id).collect::<Vec<_>>(),
                    [42, 0, 0x8000_0017]
                );
            }
        }
        assert_eq!(
            binding.ports().routes.iter().map(|route| route.index).collect::<Vec<_>>(),
            indices
        );
        instance.access_shared_handler(|host| {
            assert_eq!(!host.services.note_ports.snapshot().pending(), accepted);
            assert_eq!(host.control.restart_cohort() != restart, new_restart);
            assert!(host.control.restart_cohort().pending());
        });
    }
}

#[test]
fn actual_raw_callbacks_refuse_wrong_thread_active_all_unknown_bits_and_keep_separate_facts() {
    let mut instance = instance(true);
    let processor = instance
        .activate(
            |_, _| (),
            clack_host::prelude::PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 4,
            },
        )
        .unwrap();
    instance.access_shared_handler(|shared| shared.services.active.store(true, Ordering::Release));
    let (host, raw) = ports(&mut instance);
    unsafe { (*raw).rescan.unwrap()(host, 1 | (1 << 31)) };
    let callback = unsafe { (*raw).rescan.unwrap() };
    let query = unsafe { (*raw).supported_dialects.unwrap() };
    let address = host as usize;
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                // SAFETY: this same live wrapper remains pinned until joined. The raw
                // seam must reject on immutable Shared before any main/Cell borrow.
                let host = address as *const clap_host;
                assert_eq!(unsafe { query(host) }, 0);
                unsafe { callback(host, 2) };
            })
            .join()
            .unwrap()
    });
    instance.access_shared_handler(|shared| {
        let state = &shared.services.note_ports;
        assert_eq!(state.observed_flags.load(Ordering::Acquire), 3 | (1 << 31));
        let failures = state.failures.load(Ordering::Acquire);
        assert_ne!(failures & (1 << NotePortFailure::WrongThread as u8), 0);
        assert_ne!(failures & (1 << NotePortFailure::ActiveAll as u8), 0);
        assert_ne!(failures & (1 << NotePortFailure::UnknownFlags as u8), 0);
        assert!(state.check().is_err());
        assert!(state.retire_scanned(state.snapshot()).is_err());
    });
    drop(processor);
    instance.access_shared_handler(|shared| shared.services.active.store(false, Ordering::Release));
    instance.try_deactivate().unwrap();
}

#[test]
fn actual_active_names_with_changed_native_ids_cannot_replace_binding_or_retire_source() {
    let mut instance = instance(true);
    let binding = scan(&mut instance, offered_limits(), true, false).unwrap();
    let processor = instance
        .activate(
            |_, _| (),
            clack_host::prelude::PluginAudioConfiguration {
                sample_rate: 48_000.0,
                min_frames_count: 1,
                max_frames_count: 4,
            },
        )
        .unwrap();
    instance.access_shared_handler(|shared| shared.services.active.store(true, Ordering::Release));
    // Controlled native producer violation: NAMES advertises a swapped port
    // table while active. The test reads it through actual count/get ABI calls.
    unsafe { owned(instance.plugin_handle().as_raw()) }.mode.set(1);
    let (host, raw) = ports(&mut instance);
    unsafe { (*raw).rescan.unwrap()(host, 2) };
    assert!(service_names(&mut instance, &binding, None).is_err());
    assert_eq!(binding.contract.ports[0].native_id, 0);
    assert_eq!(
        instance.access_shared_handler(|shared| shared.services.note_ports.snapshot().flags()),
        2
    );
    drop(processor);
    instance.access_shared_handler(|shared| shared.services.active.store(false, Ordering::Release));
    instance.try_deactivate().unwrap();
}

#[test]
fn actual_metadata_only_instance_never_registers_host_note_capability() {
    let mut instance = instance(false);
    let (_, raw) = ports(&mut instance);
    assert!(raw.is_null());
    let metadata = super::super::clap_note_port_metadata::inspect_loaded(
        &unsafe { PluginEntry::load_from_raw(&ENTRY, c"/owned/restored-note-ports-metadata") }
            .unwrap(),
        ID.to_str().unwrap(),
        [7; 32],
        None,
    )
    .unwrap();
    assert_eq!(metadata.host_supported_dialects, 0);
    assert_eq!(
        metadata.input_execution,
        super::super::clap_note_port_metadata::ClapNoteExecution::Unsupported
    );
}

#[test]
fn stopped_roster_derives_end_capacity_from_delivery_without_changing_input_limits() {
    use super::super::{NativeClapNoteInput, NativeClapNoteInputProposal, NativeRequestCohort};
    use mondrian_core::NativeAudioReprepareRequest::ClapRestart;

    let make = |completion| {
        let mut proposal = NativeClapNoteInputProposal::new(
            NativeRequestCohort { request: ClapRestart, serial: 1 },
            std::num::NonZeroU64::MIN,
        )
        .unwrap();
        proposal
            .push(NativeClapNoteInput {
                native_id: 17,
                native_index: 3,
                completion,
                channel_input: match completion {
                    AudioNoteCompletionPolicy::SuccessfulKeyOffBlock => {
                        crate::AudioChannelInput::Midi1
                    }
                    AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock => {
                        crate::AudioChannelInput::Midi2
                    }
                    _ => crate::AudioChannelInput::Unsupported,
                },
            })
            .unwrap();
        proposal
    };
    let offered = offered_limits();
    let raw = make(AudioNoteCompletionPolicy::SuccessfulKeyOffBlock)
        .realize_contract(offered)
        .unwrap();
    assert_eq!(raw.limits.output_ends, 0);
    assert_eq!(raw.limits.live_voices, 0);

    let native = make(AudioNoteCompletionPolicy::NativeEnd).realize_contract(raw.limits).unwrap();
    assert_eq!(native.limits, offered);
    assert_eq!(native.ports[0].port_key, raw.ports[0].port_key);
}
