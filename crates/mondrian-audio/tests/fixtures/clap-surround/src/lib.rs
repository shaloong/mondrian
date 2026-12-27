//! Native surround oracle with independently permuted inputs and outputs.
#![deny(unsafe_op_in_unsafe_fn)]

use clap_sys::raw::*;
use clap_sys::version::CLAP_VERSION;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

const FL: u8 = CLAP_SURROUND_FL as u8;
const FR: u8 = CLAP_SURROUND_FR as u8;
const FC: u8 = CLAP_SURROUND_FC as u8;
const LF: u8 = CLAP_SURROUND_LFE as u8;
const SL: u8 = CLAP_SURROUND_SL as u8;
const SR: u8 = CLAP_SURROUND_SR as u8;
const BL: u8 = CLAP_SURROUND_BL as u8;
const BR: u8 = CLAP_SURROUND_BR as u8;
const RELAY_51: clap_id = 41;
const RELAY_71: clap_id = 79;

struct Layout {
    input: &'static [u8],
    output: &'static [u8],
}

static LAYOUTS: [Layout; 3] = [
    Layout {
        input: &[LF, SL, SR, FL, FR, FC],
        output: &[SR, FC, FR, SL, LF, FL],
    },
    Layout {
        input: &[LF, BL, BR, FL, FR, FC],
        output: &[BR, FC, FR, BL, LF, FL],
    },
    Layout {
        input: &[LF, BL, BR, SL, SR, FL, FR, FC],
        output: &[SR, FC, BR, FR, SL, BL, LF, FL],
    },
];

const fn descriptor(id: &CStr, name: &CStr) -> clap_plugin_descriptor {
    clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"Mondrian".as_ptr(),
        url: ptr::null(),
        manual_url: ptr::null(),
        support_url: ptr::null(),
        version: c"0.0.0".as_ptr(),
        description: c"Native channel order and speaker identity oracle".as_ptr(),
        features: ptr::null(),
    }
}

static DESCRIPTORS: [clap_plugin_descriptor; 5] = [
    descriptor(c"org.mondrian.fixture.surround-side", c"Surround 5.1 Side"),
    descriptor(c"org.mondrian.fixture.surround-back", c"Surround 5.1 Back"),
    descriptor(c"org.mondrian.fixture.surround-wide", c"Surround 7.1"),
    descriptor(
        c"org.mondrian.fixture.surround-aux",
        c"Auxiliary Surround 7.1",
    ),
    descriptor(
        c"org.mondrian.fixture.stereo-surround-relay",
        c"Stereo Surround Relay",
    ),
];

struct Instance {
    plugin: clap_plugin,
    layout: AtomicUsize,
    configurable: bool,
    auxiliary: bool,
    relay: bool,
}

// Selection is changed only on the inactive main thread.
unsafe fn instance<'a>(plugin: *const clap_plugin) -> &'a Instance {
    unsafe { &*(*plugin).plugin_data.cast::<Instance>() }
}

unsafe fn layout(plugin: *const clap_plugin) -> &'static Layout {
    &LAYOUTS[unsafe { instance(plugin) }.layout.load(Ordering::Relaxed)]
}

unsafe extern "C" fn init_or_start(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}

unsafe extern "C" fn noop(_: *const clap_plugin) {}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    // SAFETY: create hands the host a live Box and destroy consumes it once.
    unsafe { drop(Box::from_raw((*plugin).plugin_data.cast::<Instance>())) };
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    let layout = unsafe { layout(plugin) };
    // SAFETY: CLAP keeps the process record and each declared plane valid for this call.
    let process = unsafe { &*process };
    if unsafe { instance(plugin) }.relay {
        // SAFETY: the live process record owns the port/plane arrays and none
        // of the input planes alias output planes for this fixture.
        return unsafe { process_relay(process, layout) };
    }
    let output_index = usize::from(unsafe { instance(plugin) }.auxiliary);
    if process.audio_inputs_count != 1 || process.audio_outputs_count as usize != 1 + output_index {
        return CLAP_PROCESS_ERROR;
    }
    let input = unsafe { &*process.audio_inputs };
    let output = unsafe { &mut *process.audio_outputs.add(output_index) };
    if input.channel_count as usize != layout.input.len()
        || output.channel_count as usize != layout.output.len()
        || input.data32.is_null()
        || output.data32.is_null()
    {
        return CLAP_PROCESS_ERROR;
    }
    if output_index == 1 {
        let main = unsafe { &mut *process.audio_outputs };
        if main.channel_count as usize != layout.output.len() || main.data32.is_null() {
            return CLAP_PROCESS_ERROR;
        }
        for lane in 0..main.channel_count as usize {
            unsafe { (*main.data32.add(lane)).write_bytes(0, process.frames_count as usize) };
        }
        main.constant_mask = 0;
    }
    for (output_index, speaker) in layout.output.iter().copied().enumerate() {
        let Some(input_index) = layout.input.iter().position(|id| *id == speaker) else {
            return CLAP_PROCESS_ERROR;
        };
        let gain = f32::from(speaker + 1) / 16.0;
        unsafe {
            let source = *input.data32.add(input_index);
            let destination = *output.data32.add(output_index);
            for frame in 0..process.frames_count as usize {
                destination.add(frame).write(source.add(frame).read() * gain);
            }
        }
    }
    output.constant_mask = 0;
    CLAP_PROCESS_CONTINUE
}

// Main stereo becomes SL/SR on the auxiliary output. The auxiliary input's
// SL/SR return to Main stereo. This models a native bus round trip.
unsafe fn process_relay(process: &clap_process, layout: &Layout) -> clap_process_status {
    if process.audio_inputs_count != 2 || process.audio_outputs_count != 2 {
        return CLAP_PROCESS_ERROR;
    }
    let inputs = unsafe { std::slice::from_raw_parts(process.audio_inputs, 2) };
    let outputs = unsafe { std::slice::from_raw_parts_mut(process.audio_outputs, 2) };
    if inputs.iter().chain(outputs.iter()).any(|buffer| buffer.data32.is_null())
        || inputs[0].channel_count != 2
        || outputs[0].channel_count != 2
        || inputs[1].channel_count as usize != layout.input.len()
        || outputs[1].channel_count as usize != layout.output.len()
    {
        return CLAP_PROCESS_ERROR;
    }
    let frames = process.frames_count as usize;
    // The explicit 5.1 preset has a different transfer so PCM proves that
    // the processing worker selected it, even though both presets have the
    // same named stereo Main ports and the same authored Aux port keys.
    let auxiliary_gain = if layout.output.len() == 6 { 0.5 } else { 1.0 };
    for (lane, &speaker) in layout.output.iter().enumerate() {
        let source = [SL, SR].iter().position(|&side| side == speaker);
        unsafe {
            let target = *outputs[1].data32.add(lane);
            if let Some(source) = source {
                let source = *inputs[0].data32.add(source);
                for frame in 0..frames {
                    target.add(frame).write(source.add(frame).read() * auxiliary_gain);
                }
            } else {
                target.write_bytes(0, frames);
            }
        }
    }
    for (lane, speaker) in [SL, SR].into_iter().enumerate() {
        let Some(source) = layout.input.iter().position(|&id| id == speaker) else {
            return CLAP_PROCESS_ERROR;
        };
        unsafe {
            ptr::copy_nonoverlapping(
                *inputs[1].data32.add(source),
                *outputs[0].data32.add(lane),
                frames,
            );
        }
    }
    outputs[0].constant_mask = 0;
    outputs[1].constant_mask = 0;
    CLAP_PROCESS_CONTINUE
}

unsafe extern "C" fn port_count(plugin: *const clap_plugin, input: bool) -> u32 {
    let instance = unsafe { instance(plugin) };
    1 + u32::from(instance.relay || (!input && instance.auxiliary))
}

unsafe extern "C" fn port(
    plugin: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if index >= unsafe { port_count(plugin, input) } || info.is_null() {
        return false;
    }
    let mut name = [0; 256];
    for (slot, byte) in name.iter_mut().zip(b"Surround") {
        *slot = *byte as c_char;
    }
    let stereo_main = index == 0 && unsafe { instance(plugin) }.relay;
    unsafe {
        info.write(clap_audio_port_info {
            id: index + u32::from(!input),
            name,
            flags: if index == 0 && !(input && instance(plugin).auxiliary) {
                CLAP_AUDIO_PORT_IS_MAIN as u32
            } else {
                0
            },
            channel_count: if stereo_main {
                2
            } else {
                layout(plugin).input.len() as u32
            },
            port_type: if stereo_main {
                CLAP_PORT_STEREO
            } else {
                CLAP_PORT_SURROUND
            }
            .as_ptr(),
            in_place_pair: CLAP_INVALID_ID,
        });
    }
    true
}

unsafe extern "C" fn supports_mask(plugin: *const clap_plugin, mask: u64) -> bool {
    let matches = |layout: &Layout| mask_of(layout.input) == mask;
    if unsafe { instance(plugin) }.configurable {
        LAYOUTS.iter().any(matches)
    } else {
        matches(unsafe { layout(plugin) })
    }
}

fn mask_of(channels: &[u8]) -> u64 {
    channels.iter().fold(0, |mask, &id| mask | 1 << id)
}

unsafe fn requested_layout(
    requests: *const clap_audio_port_configuration_request,
    count: u32,
) -> Option<usize> {
    if count != 2 || requests.is_null() {
        return None;
    }
    // Both request records and their details live until the callback returns.
    let requests = unsafe { std::slice::from_raw_parts(requests, 2) };
    if requests[0].is_input == requests[1].is_input {
        return None;
    }
    let mut layouts = requests.iter().map(|port| {
        let width = port.channel_count as usize;
        if port.port_index != 0
            || !matches!(width, 6 | 8)
            || port.port_type.is_null()
            || port.port_details.is_null()
            || unsafe { CStr::from_ptr(port.port_type) } != CLAP_PORT_SURROUND
        {
            return None;
        }
        let map = unsafe { std::slice::from_raw_parts(port.port_details.cast::<u8>(), width) };
        if map.iter().any(|&id| id >= 20) {
            return None;
        }
        let mask = mask_of(map);
        LAYOUTS
            .iter()
            .position(|layout| layout.input.len() == width && mask_of(layout.input) == mask)
    });
    let first = layouts.next()??;
    (layouts.next()?? == first).then_some(first)
}

unsafe extern "C" fn can_apply(
    _: *const clap_plugin,
    requests: *const clap_audio_port_configuration_request,
    count: u32,
) -> bool {
    unsafe { requested_layout(requests, count) }.is_some()
}

unsafe extern "C" fn apply(
    plugin: *const clap_plugin,
    requests: *const clap_audio_port_configuration_request,
    count: u32,
) -> bool {
    let Some(index) = (unsafe { requested_layout(requests, count) }) else {
        return false;
    };
    let instance = unsafe { instance(plugin) };
    // A compatible initial layout should not be sent through apply.
    if index == instance.layout.load(Ordering::Relaxed) {
        return false;
    }
    instance.layout.store(index, Ordering::Relaxed);
    true
}

unsafe extern "C" fn channel_map(
    plugin: *const clap_plugin,
    input: bool,
    index: u32,
    map: *mut u8,
    capacity: u32,
) -> u32 {
    let layout = unsafe { layout(plugin) };
    let speakers = if input { layout.input } else { layout.output };
    if index >= unsafe { port_count(plugin, input) }
        || map.is_null()
        || (capacity as usize) < speakers.len()
    {
        return 0;
    }
    // SAFETY: the caller supplies capacity bytes, separate from the static map.
    unsafe { ptr::copy_nonoverlapping(speakers.as_ptr(), map, speakers.len()) };
    speakers.len() as u32
}

static PORTS: clap_plugin_audio_ports =
    clap_plugin_audio_ports { count: Some(port_count), get: Some(port) };
static SURROUND: clap_plugin_surround = clap_plugin_surround {
    is_channel_mask_supported: Some(supports_mask),
    get_channel_map: Some(channel_map),
};
static CONFIG: clap_plugin_configurable_audio_ports = clap_plugin_configurable_audio_ports {
    can_apply_configuration: Some(can_apply),
    apply_configuration: Some(apply),
};

unsafe extern "C" fn relay_preset_count(_: *const clap_plugin) -> u32 {
    2
}

unsafe extern "C" fn relay_preset(
    _: *const clap_plugin,
    index: u32,
    info: *mut clap_audio_ports_config,
) -> bool {
    let (id, label) = match index {
        0 => (RELAY_71, c"Stereo with 7.1 Aux"),
        1 => (RELAY_51, c"Stereo with 5.1 Aux"),
        _ => return false,
    };
    if info.is_null() {
        return false;
    }
    let mut name = [0; 256];
    for (slot, byte) in name.iter_mut().zip(label.to_bytes()) {
        *slot = *byte as c_char;
    }
    // SAFETY: the CLAP get callback supplies writable storage for one record.
    unsafe {
        info.write(clap_audio_ports_config {
            id,
            name,
            input_port_count: 2,
            output_port_count: 2,
            has_main_input: true,
            main_input_channel_count: 2,
            main_input_port_type: CLAP_PORT_STEREO.as_ptr(),
            has_main_output: true,
            main_output_channel_count: 2,
            main_output_port_type: CLAP_PORT_STEREO.as_ptr(),
        });
    }
    true
}

unsafe extern "C" fn select_relay_preset(plugin: *const clap_plugin, id: clap_id) -> bool {
    let layout = match id {
        RELAY_71 => 2,
        RELAY_51 => 0,
        _ => return false,
    };
    // SAFETY: CLAP calls select on the inactive instance that exposed the extension.
    unsafe { instance(plugin) }.layout.store(layout, Ordering::Relaxed);
    true
}

static RELAY_PRESETS: clap_plugin_audio_ports_config = clap_plugin_audio_ports_config {
    count: Some(relay_preset_count),
    get: Some(relay_preset),
    select: Some(select_relay_preset),
};

unsafe extern "C" fn extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    match unsafe { CStr::from_ptr(id) } {
        id if id == CLAP_EXT_AUDIO_PORTS => ptr::from_ref(&PORTS).cast(),
        id if id == CLAP_EXT_SURROUND => ptr::from_ref(&SURROUND).cast(),
        id if id == CLAP_EXT_AUDIO_PORTS_CONFIG && unsafe { instance(plugin) }.relay => {
            ptr::from_ref(&RELAY_PRESETS).cast()
        }
        id if id == CLAP_EXT_CONFIGURABLE_AUDIO_PORTS
            && unsafe { instance(plugin) }.configurable =>
        {
            ptr::from_ref(&CONFIG).cast()
        }
        _ => ptr::null(),
    }
}

unsafe extern "C" fn descriptor_count(_: *const clap_plugin_factory) -> u32 {
    DESCRIPTORS.len() as u32
}

unsafe extern "C" fn get_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    DESCRIPTORS.get(index as usize).map_or(ptr::null(), ptr::from_ref)
}

unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    if host.is_null() || id.is_null() {
        return ptr::null();
    }
    let requested = unsafe { CStr::from_ptr(id) };
    let Some(index) = DESCRIPTORS
        .iter()
        .position(|desc| unsafe { CStr::from_ptr(desc.id) } == requested)
    else {
        return ptr::null();
    };
    let owner = Box::into_raw(Box::new(Instance {
        plugin: clap_plugin {
            desc: &DESCRIPTORS[index],
            plugin_data: ptr::null_mut(),
            init: Some(init_or_start),
            destroy: Some(destroy),
            activate: Some(activate),
            deactivate: Some(noop),
            start_processing: Some(init_or_start),
            stop_processing: Some(noop),
            reset: Some(noop),
            process: Some(process),
            get_extension: Some(extension),
            on_main_thread: Some(noop),
        },
        layout: AtomicUsize::new(index.min(LAYOUTS.len() - 1)),
        configurable: index == 0,
        auxiliary: index == LAYOUTS.len(),
        relay: index == LAYOUTS.len() + 1,
    }));
    unsafe {
        (*owner).plugin.plugin_data = owner.cast();
        ptr::addr_of!((*owner).plugin)
    }
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(descriptor_count),
    get_plugin_descriptor: Some(get_descriptor),
    create_plugin: Some(create),
};

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}

unsafe extern "C" fn entry_deinit() {}

unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
    if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        ptr::from_ref(&FACTORY).cast()
    } else {
        ptr::null()
    }
}

#[unsafe(no_mangle)]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(get_factory),
};
