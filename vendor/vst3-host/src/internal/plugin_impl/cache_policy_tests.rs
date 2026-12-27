//! Owned SDK bootstrap plus counted COM interfaces; no DSP/third-party qualification.
use super::*;
use crate::midi::PluginEventData;
use crate::{PluginInterface as InterfaceKind, PluginInterfaceSupport};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use vst3::Class;

#[derive(Default)]
struct Calls {
    values: [AtomicUsize; 9],
    mapped_program: AtomicBool,
    multiple_program_units: AtomicBool,
    remapped_program_unit: AtomicBool,
    invalid_program_count: AtomicBool,
    drops: AtomicUsize,
    note_expression_query: Option<NoteExpressionQuery>,
}

struct NoteExpressionQuery {
    bus: i32,
    channel: i16,
    count: i32,
    ids: &'static [u32],
}
impl Calls {
    fn hit(&self, kind: usize) {
        self.values[kind].fetch_add(1, Ordering::Relaxed);
    }
    fn snapshot(&self) -> [usize; 9] {
        std::array::from_fn(|i| self.values[i].load(Ordering::Relaxed))
    }
}
struct CountedNative {
    calls: Arc<Calls>,
}
impl Class for CountedNative {
    type Interfaces = (
        IComponent,
        IEditController,
        IMidiMapping,
        IUnitInfo,
        IProgramListData,
        IUnitData,
        INoteExpressionController,
    );
}
impl Drop for CountedNative {
    fn drop(&mut self) {
        self.calls.drops.fetch_add(1, Ordering::Relaxed);
    }
}
impl IPluginBaseTrait for CountedNative {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        self.calls.hit(8);
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        self.calls.hit(8);
        kResultOk
    }
}
impl IComponentTrait for CountedNative {
    unsafe fn getControllerClassId(&self, arg0: *mut TUID) -> tresult {
        let _ = arg0;
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn setIoMode(&self, arg0: IoMode) -> tresult {
        let _ = arg0;
        self.calls.hit(0);
        kNotImplemented
    }
    // SDK enum constants use signed storage on Windows and unsigned elsewhere.
    #[allow(clippy::unnecessary_cast)]
    unsafe fn getBusCount(&self, arg0: MediaType, arg1: BusDirection) -> int32 {
        let _ = (arg0, arg1);
        self.calls.hit(0);
        if arg0 == kEvent as i32 && arg1 == kInput as i32 {
            1
        } else {
            0
        }
    }
    unsafe fn getBusInfo(
        &self,
        arg0: MediaType,
        arg1: BusDirection,
        arg2: int32,
        arg3: *mut BusInfo,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3);
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn getRoutingInfo(&self, arg0: *mut RoutingInfo, arg1: *mut RoutingInfo) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn activateBus(
        &self,
        arg0: MediaType,
        arg1: BusDirection,
        arg2: int32,
        arg3: TBool,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3);
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn setActive(&self, arg0: TBool) -> tresult {
        let _ = arg0;
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn setState(&self, arg0: *mut IBStream) -> tresult {
        let _ = arg0;
        self.calls.hit(0);
        kNotImplemented
    }
    unsafe fn getState(&self, arg0: *mut IBStream) -> tresult {
        let _ = arg0;
        self.calls.hit(0);
        kNotImplemented
    }
}
impl IEditControllerTrait for CountedNative {
    unsafe fn setComponentState(&self, arg0: *mut IBStream) -> tresult {
        let _ = arg0;
        self.calls.hit(3);
        kNotImplemented
    }
    unsafe fn setState(&self, arg0: *mut IBStream) -> tresult {
        let _ = arg0;
        self.calls.hit(3);
        kNotImplemented
    }
    unsafe fn getState(&self, arg0: *mut IBStream) -> tresult {
        let _ = arg0;
        self.calls.hit(3);
        kNotImplemented
    }
    unsafe fn getParameterCount(&self) -> int32 {
        self.calls.hit(3);
        if self.calls.multiple_program_units.load(Ordering::Relaxed) {
            2
        } else {
            1
        }
    }
    unsafe fn getParameterInfo(&self, arg0: int32, arg1: *mut ParameterInfo) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(3);
        if arg0 < 0
            || arg0 > i32::from(self.calls.multiple_program_units.load(Ordering::Relaxed))
            || arg1.is_null()
        {
            return kInvalidArgument;
        }
        // SAFETY: the host supplies one valid fixed SDK output slot.
        unsafe {
            *arg1 = std::mem::zeroed();
            (*arg1).id = 42 + arg0 as u32;
            (*arg1).unitId = arg0;
            (*arg1).stepCount = 3 + arg0;
            (*arg1).flags = ParameterInfo_::ParameterFlags_::kIsProgramChange;
        }
        kResultOk
    }
    unsafe fn getParamStringByValue(
        &self,
        arg0: ParamID,
        arg1: ParamValue,
        arg2: *mut String128,
    ) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(3);
        kNotImplemented
    }
    unsafe fn getParamValueByString(
        &self,
        arg0: ParamID,
        arg1: *mut TChar,
        arg2: *mut ParamValue,
    ) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(3);
        kNotImplemented
    }
    unsafe fn normalizedParamToPlain(&self, arg0: ParamID, arg1: ParamValue) -> ParamValue {
        let _ = (arg0, arg1);
        self.calls.hit(3);
        arg1
    }
    unsafe fn plainParamToNormalized(&self, arg0: ParamID, arg1: ParamValue) -> ParamValue {
        let _ = (arg0, arg1);
        self.calls.hit(3);
        arg1
    }
    unsafe fn getParamNormalized(&self, arg0: ParamID) -> ParamValue {
        let _ = arg0;
        self.calls.hit(3);
        0.5
    }
    unsafe fn setParamNormalized(&self, arg0: ParamID, arg1: ParamValue) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(7);
        kResultOk
    }
    unsafe fn setComponentHandler(&self, arg0: *mut IComponentHandler) -> tresult {
        let _ = arg0;
        self.calls.hit(3);
        kResultOk
    }
    unsafe fn createView(&self, arg0: FIDString) -> *mut IPlugView {
        let _ = arg0;
        self.calls.hit(3);
        std::ptr::null_mut()
    }
}
impl IMidiMappingTrait for CountedNative {
    unsafe fn getMidiControllerAssignment(
        &self,
        arg0: int32,
        arg1: int16,
        arg2: CtrlNumber,
        arg3: *mut ParamID,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3);
        self.calls.hit(1);
        let id = match arg2 as u16 {
            130 if self.calls.mapped_program.load(Ordering::Relaxed) => 41,
            10 | 120 | 121 | 123 | 128 | 129 => 40,
            _ => return kResultFalse,
        };
        if arg3.is_null() {
            return kInvalidArgument;
        }
        unsafe {
            *arg3 = id;
        }
        kResultOk
    }
}
impl IUnitInfoTrait for CountedNative {
    unsafe fn getUnitCount(&self) -> int32 {
        self.calls.hit(2);
        if self.calls.multiple_program_units.load(Ordering::Relaxed) {
            2
        } else {
            1
        }
    }
    unsafe fn getUnitInfo(&self, arg0: int32, arg1: *mut UnitInfo) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(2);
        if arg0 < 0
            || arg0 > i32::from(self.calls.multiple_program_units.load(Ordering::Relaxed))
            || arg1.is_null()
        {
            return kInvalidArgument;
        }
        // SAFETY: the host supplies one valid fixed SDK output slot.
        unsafe {
            *arg1 = std::mem::zeroed();
            (*arg1).id = arg0;
            (*arg1).parentUnitId = if arg0 == 0 { -1 } else { 0 };
            (*arg1).programListId = 11 + arg0;
        }
        kResultOk
    }
    unsafe fn getProgramListCount(&self) -> int32 {
        self.calls.hit(2);
        if self.calls.multiple_program_units.load(Ordering::Relaxed) {
            2
        } else {
            1
        }
    }
    unsafe fn getProgramListInfo(&self, arg0: int32, arg1: *mut ProgramListInfo) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(2);
        if arg0 < 0
            || arg0 > i32::from(self.calls.multiple_program_units.load(Ordering::Relaxed))
            || arg1.is_null()
        {
            return kInvalidArgument;
        }
        // SAFETY: the host supplies one valid fixed SDK output slot.
        unsafe {
            *arg1 = std::mem::zeroed();
            (*arg1).id = 11 + arg0;
            (*arg1).programCount = if self.calls.invalid_program_count.load(Ordering::Relaxed) {
                -1
            } else {
                4 + arg0
            };
        }
        kResultOk
    }
    unsafe fn getProgramName(
        &self,
        arg0: ProgramListID,
        arg1: int32,
        arg2: *mut String128,
    ) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(2);
        if arg2.is_null() {
            return kInvalidArgument;
        }
        unsafe {
            *arg2 = [0; 128];
        }
        kResultOk
    }
    unsafe fn getProgramInfo(
        &self,
        arg0: ProgramListID,
        arg1: int32,
        arg2: vst3::Steinberg::Vst::CString,
        arg3: *mut String128,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3);
        self.calls.hit(2);
        kNotImplemented
    }
    unsafe fn hasProgramPitchNames(&self, arg0: ProgramListID, arg1: int32) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(2);
        kResultFalse
    }
    unsafe fn getProgramPitchName(
        &self,
        arg0: ProgramListID,
        arg1: int32,
        arg2: int16,
        arg3: *mut String128,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3);
        self.calls.hit(2);
        kNotImplemented
    }
    unsafe fn getSelectedUnit(&self) -> UnitID {
        self.calls.hit(2);
        0
    }
    unsafe fn selectUnit(&self, arg0: UnitID) -> tresult {
        let _ = arg0;
        self.calls.hit(2);
        kResultOk
    }
    unsafe fn getUnitByBus(
        &self,
        arg0: MediaType,
        arg1: BusDirection,
        arg2: int32,
        arg3: int32,
        arg4: *mut UnitID,
    ) -> tresult {
        self.calls.hit(2);
        if self.calls.multiple_program_units.load(Ordering::Relaxed)
            && arg0 == sdk_enum_i32(kEvent)
            && arg1 == sdk_enum_i32(kInput)
            && (0..2).contains(&arg2)
            && (0..2).contains(&arg3)
            && !arg4.is_null()
        {
            let alternate = i32::from(self.calls.remapped_program_unit.load(Ordering::Relaxed));
            // SAFETY: the host supplies a live UnitID output slot.
            unsafe {
                *arg4 = (arg2 + arg3 + alternate) % 2;
            }
            kResultOk
        } else {
            kNotImplemented
        }
    }
    unsafe fn setUnitProgramData(&self, arg0: int32, arg1: int32, arg2: *mut IBStream) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(2);
        kNotImplemented
    }
}
impl IProgramListDataTrait for CountedNative {
    unsafe fn programDataSupported(&self, arg0: ProgramListID) -> tresult {
        let _ = arg0;
        self.calls.hit(4);
        kResultOk
    }
    unsafe fn getProgramData(
        &self,
        arg0: ProgramListID,
        arg1: int32,
        arg2: *mut IBStream,
    ) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(4);
        kResultOk
    }
    unsafe fn setProgramData(
        &self,
        arg0: ProgramListID,
        arg1: int32,
        arg2: *mut IBStream,
    ) -> tresult {
        let _ = (arg0, arg1, arg2);
        self.calls.hit(4);
        kResultOk
    }
}
impl IUnitDataTrait for CountedNative {
    unsafe fn unitDataSupported(&self, arg0: UnitID) -> tresult {
        let _ = arg0;
        self.calls.hit(5);
        kResultOk
    }
    unsafe fn getUnitData(&self, arg0: UnitID, arg1: *mut IBStream) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(5);
        kResultOk
    }
    unsafe fn setUnitData(&self, arg0: UnitID, arg1: *mut IBStream) -> tresult {
        let _ = (arg0, arg1);
        self.calls.hit(5);
        kResultOk
    }
}
impl INoteExpressionControllerTrait for CountedNative {
    unsafe fn getNoteExpressionCount(&self, arg0: int32, arg1: int16) -> int32 {
        self.calls.hit(6);
        match &self.calls.note_expression_query {
            Some(query) if (arg0, arg1) == (query.bus, query.channel) => query.count,
            Some(_) => -1,
            None => 1,
        }
    }
    unsafe fn getNoteExpressionInfo(
        &self,
        arg0: int32,
        arg1: int16,
        arg2: int32,
        arg3: *mut NoteExpressionTypeInfo,
    ) -> tresult {
        self.calls.hit(6);
        let id = match &self.calls.note_expression_query {
            Some(query) if (arg0, arg1) == (query.bus, query.channel) => usize::try_from(arg2)
                .ok()
                .and_then(|index| query.ids.get(index).copied()),
            None if arg2 == 0 => Some(0),
            _ => None,
        };
        let Some(id) = id.filter(|_| !arg3.is_null()) else {
            return kInvalidArgument;
        };
        // SAFETY: the host supplies one valid fixed SDK output slot.
        unsafe {
            *arg3 = std::mem::zeroed();
            (*arg3).typeId = id;
            (*arg3).valueDesc.maximum = 1.0;
        }
        kResultOk
    }
    unsafe fn getNoteExpressionStringByValue(
        &self,
        arg0: int32,
        arg1: int16,
        arg2: NoteExpressionTypeID,
        arg3: NoteExpressionValue,
        arg4: *mut String128,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3, arg4);
        self.calls.hit(6);
        kNotImplemented
    }
    unsafe fn getNoteExpressionValueByString(
        &self,
        arg0: int32,
        arg1: int16,
        arg2: NoteExpressionTypeID,
        arg3: *const TChar,
        arg4: *mut NoteExpressionValue,
    ) -> tresult {
        let _ = (arg0, arg1, arg2, arg3, arg4);
        self.calls.hit(6);
        kNotImplemented
    }
}

#[test]
fn note_expression_query_preserves_native_address_and_validates_complete_metadata() {
    use crate::midi::MAX_NOTE_EXPRESSIONS_PER_CHANNEL;
    let bus = 2;
    let channel = 9;
    let inspect = |count, ids| {
        let calls = Arc::new(Calls {
            note_expression_query: Some(NoteExpressionQuery {
                bus,
                channel,
                count,
                ids,
            }),
            ..Calls::default()
        });
        let controller = ComWrapper::new(CountedNative {
            calls: calls.clone(),
        })
        .to_com_ptr::<INoteExpressionController>()
        .unwrap();
        let result = read_note_expressions(&controller, bus, channel);
        (result, calls.snapshot()[6])
    };
    let (valid, calls) = inspect(2, &[2, 1024]);
    let ids: Vec<_> = valid
        .unwrap()
        .into_iter()
        .map(|info| info.kind.type_id())
        .collect();
    assert_eq!(ids, [2, 1024]);
    assert_eq!(calls, 3);

    let (empty, calls) = inspect(0, &[]);
    assert!(empty.unwrap().is_empty());
    assert_eq!(calls, 1);
    for count in [-1, MAX_NOTE_EXPRESSIONS_PER_CHANNEL as i32 + 1] {
        let (invalid, calls) = inspect(count, &[]);
        assert!(invalid.is_err());
        assert_eq!(calls, 1);
    }
    for ids in [&[2][..], &[2, 2], &[2, u32::MAX]] {
        let (invalid, calls) = inspect(2, ids);
        assert!(invalid.is_err());
        assert_eq!(calls, 3);
    }
}

fn sdk_note_expression_synth() -> crate::Plugin {
    let path = std::env::var_os("MONDRIAN_VST3_NOTE_EXPRESSION_TEST_PLUGIN")
        .expect("provide the SDK Note Expression Synth bundle path");
    let path = std::path::PathBuf::from(path);
    assert!(path.is_absolute());
    let mut host = crate::Vst3Host::builder()
        .with_process_isolation(false)
        .build()
        .unwrap();
    // The SDK's headless processor class uses the same expression controller.
    host.load_plugin_class(&path, "6EE65CD1B83A4AF480AA7929AEA6B8A0")
        .unwrap()
}

#[test]
#[ignore = "requires the unmodified Steinberg SDK AGain Simple meter plugin"]
fn sdk_again_meter_projects_prepared_dsp_output_to_the_same_scoped_controller() {
    use crate::audio::ProcessingResourceBounds;
    let path =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_VST3_METER_TEST_PLUGIN").unwrap());
    assert!(path.is_absolute());
    let details = crate::get_detailed_plugin_info(&path).unwrap();
    let class = details
        .classes
        .iter()
        .find(|class| class.category == "Audio Module Class" && class.name.contains("AGain"))
        .expect("SDK AGain Simple audio class");
    let mut probe_host = crate::Vst3Host::builder()
        .with_process_isolation(false)
        .build()
        .unwrap();
    let probe = probe_host
        .load_plugin_class(&path, &class.class_id)
        .unwrap();
    let parameters = probe.get_parameters().unwrap();
    let meter = parameters
        .iter()
        .find(|parameter| parameter.is_read_only && parameter.name == "VuPPM")
        .unwrap()
        .id;
    let gain = parameters
        .iter()
        .find(|parameter| parameter.name == "Gain")
        .unwrap()
        .id;
    let bypass = parameters
        .iter()
        .find(|parameter| parameter.is_bypass)
        .unwrap()
        .id;
    drop(probe);
    drop(probe_host);

    let frames = 64;
    let bounds = ProcessingResourceBounds::new(1, 2, 4, frames)
        .unwrap()
        .with_parameter_input(parameters.len(), parameters.len())
        .unwrap()
        .with_parameter_output(parameters.len(), parameters.len() * frames)
        .unwrap();
    let mut host = crate::Vst3Host::builder()
        .with_process_isolation(false)
        .sample_rate(48_000.0)
        .block_size(frames)
        .input_channels(2)
        .output_channels(2)
        .processing_resource_bounds(bounds)
        .build()
        .unwrap();
    let mut plugin = host.load_plugin_class(&path, &class.class_id).unwrap();
    plugin.set_parameter(gain, 1.0).unwrap();
    plugin.set_parameter(bypass, 0.0).unwrap();
    let mut buffers = plugin.create_bus_audio_buffers(frames).unwrap();
    plugin.start_processing().unwrap();
    {
        let mut split = plugin.split_editor_processing().unwrap();
        split.editor.service_controller().unwrap();
        let source = split.editor.editor_event_source_status().unwrap();
        let mut last = split.editor.parameter(meter).unwrap();
        for amplitude in [0.25_f32, 0.75, 0.0, 0.5, 0.5] {
            for input in &mut buffers.inputs {
                for channel in &mut input.channels {
                    channel.fill(amplitude);
                }
            }
            let (result, allocations) =
                crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                    split.processor.process_bus_audio(&mut buffers)
                });
            result.unwrap();
            assert_eq!(
                allocations, 0,
                "prepared native output must not allocate on the host signal path"
            );
            assert_eq!(
                split.editor.parameter(meter).unwrap(),
                last,
                "DSP output remains execution feedback until the control role services it"
            );
            let peak = buffers
                .outputs
                .iter()
                .flat_map(|bus| &bus.channels)
                .flat_map(|channel| channel.iter())
                .map(|sample| sample.abs())
                .fold(0.0_f32, f32::max);
            assert!((peak - amplitude).abs() < 1e-6);
            split.editor.service_output_parameter_feedback().unwrap();
            last = split.editor.parameter(meter).unwrap();
            assert!(
                (last - f64::from(peak)).abs() < 1e-6,
                "meter follows the actual PCM"
            );
            assert_eq!(split.editor.editor_event_source_status().unwrap(), source);
        }
    }
    plugin.stop_processing().unwrap();
}

#[test]
#[ignore = "requires the Steinberg SDK Note Expression Synth reference binary"]
fn sdk_note_expression_synth_invalidates_declarations_without_audio_restart() {
    use crate::midi::NoteExpressionType;
    let mut plugin = sdk_note_expression_synth();
    // Explicitly select the two declared modes so the initial preset is immaterial.
    let range = plugin.find_parameter("Tuning Range").unwrap();
    plugin.set_parameter(range.id, 0.0).unwrap();
    let first = plugin.note_expressions_for(0, 0).unwrap();
    let buses = plugin.native_event_bus_info().unwrap();
    let outside = i16::try_from(buses.inputs[0].channel_count).unwrap();
    assert!(plugin.note_expressions_for(0, outside).is_err());
    let revision = plugin.note_expression_revision().unwrap().unwrap();
    let restart = plugin.pending_restart_cohort();

    let mut buffers = plugin.create_bus_audio_buffers(64).unwrap();
    plugin.start_processing().unwrap();
    plugin.set_parameter(range.id, 1.0).unwrap();
    assert_eq!(plugin.pending_restart_cohort(), restart);
    plugin.process_bus_audio(&mut buffers).unwrap();
    plugin.stop_processing().unwrap();
    let second = plugin.note_expressions_for(0, 0).unwrap();
    let tuning_bounds = |rows: &[crate::midi::NoteExpressionInfo]| {
        let tuning = rows
            .iter()
            .find(|row| row.kind == NoteExpressionType::Tuning)
            .unwrap();
        (tuning.min, tuning.max)
    };
    let (low, high) = tuning_bounds(&first);
    let (narrow_low, narrow_high) = tuning_bounds(&second);
    assert!(narrow_low > low && narrow_high < high);
    assert_eq!(second.len(), first.len() + 1);
    assert_eq!(
        plugin.note_expression_revision().unwrap(),
        Some(revision + 1)
    );
    assert_eq!(plugin.pending_restart_cohort(), restart);

    plugin.set_parameter(range.id, 0.0).unwrap();
    assert_eq!(plugin.note_expressions_for(0, 0).unwrap(), first);
    assert_eq!(
        plugin.note_expression_revision().unwrap(),
        Some(revision + 2)
    );
    assert_eq!(plugin.pending_restart_cohort(), restart);
}

#[test]
#[ignore = "requires the Steinberg SDK Note Expression Synth reference binary"]
fn sdk_note_expression_synth_applies_checked_tuning_to_the_target_voice() {
    use crate::audio::{ProcessMusicalReference, ProcessTimelineContext};
    use crate::midi::NoteExpressionType;
    use std::f64::consts::TAU;

    const SAMPLE_RATE: u32 = 48_000;
    const NATIVE_BLOCK: usize = 257;
    const ONSET: usize = 17;
    const RETUNE: usize = 6 * NATIVE_BLOCK + 48;
    // The SDK example applies expressions before rendering its internal 32-frame voice
    // chunk. The host's exact ABI offset is tested independently of that quantization.
    const SDK_VOICE_BOUNDARY: usize = 6 * NATIVE_BLOCK + 32;
    const FRAMES: usize = 4_096;
    const SEMITONES: f64 = 7.0;
    let render = |tuned| {
        let mut plugin = sdk_note_expression_synth();
        plugin
            .reconfigure(f64::from(SAMPLE_RATE), NATIVE_BLOCK)
            .unwrap();
        for (name, value) in [
            ("Master Tuning", 0.5),
            ("Tuning Range", 0.0),
            ("Noise Volume", 0.0),
            ("Sinus Volume", 1.0),
            ("Triangle Volume", 0.0),
            ("Square Volume", 0.0),
        ] {
            plugin.set_parameter_by_name(name, value).unwrap();
        }
        let tuning = plugin
            .note_expressions_for(0, 0)
            .unwrap()
            .into_iter()
            .find(|info| info.kind == NoteExpressionType::Tuning)
            .unwrap();
        // VST3's standard tuning type spans ten octaves either way.
        let normalized = SEMITONES / 240.0 + 0.5;
        assert!((tuning.min..=tuning.max).contains(&normalized));
        let note_id = 73;
        let mut events = vec![PluginEvent {
            bus_index: 0,
            sample_offset: ONSET as i32,
            ppq_position: 0.0,
            flags: 0,
            data: PluginEventData::NoteOn {
                channel: 0,
                pitch: 69,
                tuning: 0.0,
                velocity: 1.0,
                length: 0,
                note_id,
            },
        }];
        if tuned {
            events.push(PluginEvent {
                bus_index: 0,
                sample_offset: RETUNE as i32,
                ppq_position: 0.0,
                flags: 0,
                data: PluginEventData::NoteExpressionValue {
                    type_id: tuning.kind.type_id(),
                    note_id,
                    value: normalized,
                },
            });
        }
        let mut buffers = plugin.create_bus_audio_buffers(FRAMES).unwrap();
        plugin.start_processing().unwrap();
        plugin
            .set_process_musical_timeline_context(
                ProcessTimelineContext {
                    sample_position: 768,
                    sample_rate: SAMPLE_RATE,
                },
                ProcessMusicalReference::new(0, 1, 1, 2).unwrap(),
            )
            .unwrap();
        plugin
            .process_bus_audio_with_note_events(&mut buffers, &events)
            .unwrap();
        plugin.stop_processing().unwrap();
        buffers.outputs.remove(0).channels.remove(0)
    };

    let reference = render(false);
    let tuned = render(true);
    assert!(reference
        .iter()
        .chain(&tuned)
        .all(|sample| sample.is_finite()));
    assert!(tuned[..ONSET].iter().all(|sample| sample.abs() < 1e-6));
    let first_changed = reference
        .iter()
        .zip(&tuned)
        .position(|(a, b)| (a - b).abs() >= 1e-6);
    assert!(
        first_changed.is_some_and(|sample| (SDK_VOICE_BOUNDARY..RETUNE).contains(&sample)),
        "expected the SDK's voice-chunk onset, observed {first_changed:?}",
    );
    let power = |pcm: &[f32], frequency: f64| {
        let (mut real, mut imag) = (0.0, 0.0);
        for (index, &sample) in pcm.iter().enumerate() {
            let phase = TAU * frequency * index as f64 / f64::from(SAMPLE_RATE);
            let weight = 0.5 - 0.5 * (TAU * index as f64 / (pcm.len() - 1) as f64).cos();
            let (sin, cos) = phase.sin_cos();
            real += f64::from(sample) * weight * cos;
            imag += f64::from(sample) * weight * sin;
        }
        real * real + imag * imag
    };
    let original = 440.0;
    let target = original * 2.0_f64.powf(SEMITONES / 12.0);
    for (pcm, wanted, unwanted) in [
        (&reference[2_048..], original, target),
        (&tuned[2_048..], target, original),
    ] {
        let signal = power(pcm, wanted);
        assert!(
            signal > 1e-4 && signal > 16.0 * power(pcm, unwanted),
            "expected {wanted} Hz",
        );
    }
}

/// Restore both original native interfaces before PluginImpl's normal Drop,
/// including unwinding. The processor, connection and module are never replaced.
struct Probe {
    native: PluginImpl,
    component: Option<ComPtr<IComponent>>,
    controller: Option<ComPtr<IEditController>>,
    original_event_inputs: Vec<EventBusActivation>,
    calls: Arc<Calls>,
}
impl Probe {
    fn new(policy: PluginInterfaceSupport) -> Self {
        let path = std::env::var_os("MONDRIAN_VST3_INITIAL_VALUES_TEST_PLUGIN")
            .expect("owned existing SDK fixture DLL");
        let path = std::path::PathBuf::from(path);
        assert!(path.is_absolute());
        let native =
            PluginImpl::load_with_class(&path, Some("61921CF43A2B4A68AE5AE08241D85E22"), policy)
                .expect("actual SDK component/module bootstrap");
        assert!(native.controller.is_some());
        let calls = Arc::new(Calls::default());
        calls.mapped_program.store(true, Ordering::Relaxed);
        let counted = ComWrapper::new(CountedNative {
            calls: calls.clone(),
        });
        let component = counted.to_com_ptr::<IComponent>().unwrap();
        let controller = counted.to_com_ptr::<IEditController>().unwrap();
        let mut probe = Self {
            native,
            component: None,
            controller: None,
            original_event_inputs: Vec::new(),
            calls,
        };
        probe.component = Some(std::mem::replace(&mut probe.native.component, component));
        probe.controller = probe.native.controller.replace(controller);
        // The counted component declares one event bus. Keep its retained
        // activation consistent while the substituted interfaces are installed.
        probe.original_event_inputs = std::mem::replace(
            &mut probe.native.bus_activation.event_inputs,
            vec![EventBusActivation {
                role: crate::audio::NativeEventBusRole::Main,
                channel_count: 16,
                active: true,
            }],
        );
        probe.native.refresh_midi_mapping_cache();
        probe.native.refresh_program_change_cache();
        probe
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        // No fallible operation or native callback before both restores.
        self.native.bus_activation.event_inputs = std::mem::take(&mut self.original_event_inputs);
        let counted_component = self
            .component
            .take()
            .map(|original| std::mem::replace(&mut self.native.component, original));
        let counted_controller = self
            .controller
            .take()
            .map(|original| self.native.controller.replace(original));
        drop(counted_controller);
        drop(counted_component);
    }
}
fn refused<T>(result: Result<T>, expected: InterfaceKind) {
    assert!(matches!(result,Err(Error::InterfaceNotConsumed(actual)) if actual==expected));
}
fn program() -> MidiEvent {
    MidiEvent::ProgramChange {
        channel: MidiChannel::Ch1,
        program: 2,
    }
}
fn mapped_events() -> [MidiEvent; 3] {
    [
        MidiEvent::ControlChange {
            channel: MidiChannel::Ch1,
            controller: 10,
            value: 64,
        },
        MidiEvent::PitchBend {
            channel: MidiChannel::Ch1,
            value: 8192,
        },
        MidiEvent::ChannelAftertouch {
            channel: MidiChannel::Ch1,
            pressure: 64,
        },
    ]
}

fn generic_note_expressions() -> [PluginEvent; 3] {
    [
        PluginEventData::NoteExpressionValue {
            type_id: 0,
            note_id: 1,
            value: 0.5,
        },
        PluginEventData::NoteExpressionText {
            type_id: 0,
            note_id: 1,
            text: vec![65, 66],
        },
        PluginEventData::NoteExpressionIntValue {
            type_id: 0,
            note_id: 1,
            value: 123,
        },
    ]
    .map(|data| PluginEvent {
        bus_index: 0,
        sample_offset: 3,
        ppq_position: 0.0,
        flags: 0,
        data,
    })
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_cache_policy_disabled_refuses_consumers_without_optional_queries_or_mutation() {
    use crate::plugin::{NativeEditorEvent, ParameterEdit, ParameterEditKind};

    let mut p = Probe::new(PluginInterfaceSupport::none());
    assert_eq!(p.calls.snapshot(), [0; 9]);
    // Nonempty real callback/cohort obligations cannot be erased by policy.
    let handler = p.native.component_handler.as_ref().unwrap();
    unsafe {
        assert_eq!(handler.beginEdit(5), kResultOk);
        assert_eq!(handler.performEdit(5, 0.25), kResultOk);
        assert_eq!(handler.endEdit(5), kResultOk);
        assert_eq!(handler.restartComponent(20), kResultOk);
    }
    let mut source_events = Vec::with_capacity(4);
    let mut source_feedback = Vec::with_capacity(1);
    let source = handler
        .observe_editor_source_bounded(4, &mut source_events, &mut source_feedback)
        .unwrap();
    let cohort = p.native.pending_restart_cohort();
    assert_eq!(source.pending_events(), 4);
    assert_eq!(source.pending_dsp_feedback_values(), 1);
    assert_eq!(cohort.unwrap().flags().bits(), 20);
    assert_eq!(
        source_events,
        [
            NativeEditorEvent::Parameter(ParameterEdit {
                id: 5,
                kind: ParameterEditKind::BeginGesture,
                value: None,
            }),
            NativeEditorEvent::Parameter(ParameterEdit {
                id: 5,
                kind: ParameterEditKind::ValueChange,
                value: Some(0.25),
            }),
            NativeEditorEvent::Parameter(ParameterEdit {
                id: 5,
                kind: ParameterEditKind::EndGesture,
                value: None,
            }),
            NativeEditorEvent::ParameterRescanRequested {
                flags: 20,
                cohort: cohort.unwrap(),
            },
        ]
    );
    assert_eq!(source_feedback, [(5, 0.25)]);
    p.native.dirty_caches = DirtyCaches {
        midi_mapping: true,
        program_change: true,
    };
    p.native.service_control_thread_caches();
    p.native.refresh_midi_mapping_cache();
    p.native.refresh_program_change_cache();
    refused(
        p.native.checked_midi_cc_to_parameter(0, 0, 130),
        InterfaceKind::MidiMapping,
    );
    assert_eq!(p.native.midi_cc_to_parameter(0, 0, 10), None);
    for event in mapped_events() {
        refused(
            p.native.send_midi_event_at(event, 3),
            InterfaceKind::MidiMapping,
        );
    }
    refused(
        p.native.send_midi_event_at(program(), 3),
        InterfaceKind::MidiMapping,
    );
    refused(p.native.get_units(), InterfaceKind::UnitInfo);
    refused(p.native.select_program(0, 2), InterfaceKind::UnitInfo);
    refused(p.native.selected_unit(), InterfaceKind::UnitInfo);
    refused(p.native.select_unit(0), InterfaceKind::UnitInfo);
    refused(p.native.program_pitch_names(11, 0), InterfaceKind::UnitInfo);
    refused(
        p.native.get_program_data(11, 0),
        InterfaceKind::ProgramListData,
    );
    refused(
        p.native.set_program_data(11, 0, &[1]),
        InterfaceKind::ProgramListData,
    );
    refused(p.native.get_unit_data(0), InterfaceKind::UnitData);
    refused(p.native.set_unit_data(0, &[1]), InterfaceKind::UnitData);
    refused(
        p.native.note_expressions(0, 0),
        InterfaceKind::NoteExpressionController,
    );
    refused(
        p.native.send_note_expression(
            crate::midi::NoteId(1),
            crate::midi::NoteExpressionType::Volume,
            0.5,
            0,
        ),
        InterfaceKind::NoteExpressionController,
    );
    for event in generic_note_expressions() {
        refused(
            p.native.send_plugin_event(event),
            InterfaceKind::NoteExpressionController,
        );
    }
    assert_eq!(p.calls.snapshot(), [0; 9]);
    assert!(p.native.input_events.is_empty());
    assert!(p.native.pending_param_changes.is_empty());
    assert_eq!(p.native.editor_event_source_status().unwrap(), source);
    assert_eq!(p.native.pending_restart_cohort(), cohort);
    let mut retained_events = Vec::with_capacity(4);
    let mut retained_feedback = Vec::with_capacity(1);
    assert_eq!(
        p.native
            .component_handler
            .as_ref()
            .unwrap()
            .observe_editor_source_bounded(4, &mut retained_events, &mut retained_feedback)
            .unwrap(),
        source
    );
    assert_eq!(retained_events, source_events);
    assert_eq!(retained_feedback, source_feedback);
    // Generic SysEx is a core event and remains independent of expression policy.
    p.native
        .send_plugin_event(PluginEvent::sysex(vec![0xf0, 0x7d, 0xf7]))
        .unwrap();
    assert_eq!(p.native.input_events.events.lock().unwrap().len(), 1);
    p.native.input_events.clear();
    // Mapping policy must not disable ordinary notes or true poly pressure.
    p.native.note_on(MidiChannel::Ch1, 60, 100, 0).unwrap();
    p.native
        .send_midi_event(MidiEvent::NoteOn {
            channel: MidiChannel::Ch2,
            note: 64,
            velocity: 100,
        })
        .unwrap();
    p.native
        .send_midi_event(MidiEvent::PolyAftertouch {
            channel: MidiChannel::Ch2,
            note: 64,
            pressure: 64,
        })
        .unwrap();
    p.native.input_events.clear();
    p.native.midi_panic().unwrap();
    let events = p.native.input_events.events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events
        .iter()
        .all(|event| matches!(event.data, PluginEventData::NoteOff { .. })));
    drop(events);
    assert!(p.native.active_notes.is_empty());
    assert!(p
        .native
        .ordinary_note_counts
        .iter()
        .all(|count| *count == 0));
    assert_eq!(p.calls.snapshot(), [0; 9]);
    assert!(p.native.pending_param_changes.is_empty());
    let calls = p.calls.clone();
    drop(p);
    assert_eq!(
        calls.values[8].load(Ordering::Relaxed),
        0,
        "counted interfaces were restored before native terminate"
    );
    assert_eq!(calls.drops.load(Ordering::Relaxed), 1);
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_cache_policy_default_preserves_mapping_fallback_and_panic_consumers() {
    let mut p = Probe::new(PluginInterfaceSupport::default());
    let calls = p.calls.snapshot();
    assert_eq!(calls[0], 1);
    assert_eq!(calls[1], MIDI_CHANNEL_COUNT * MIDI_CONTROLLER_COUNT);
    assert!(calls[2] > 0 && calls[3] > 0);
    assert_eq!(
        p.native.checked_midi_cc_to_parameter(0, 0, 130).unwrap(),
        Some(41)
    );
    p.native.send_midi_event_at(program(), 3).unwrap();
    assert_eq!(p.native.pending_param_changes.last().unwrap().id, 41);
    assert_eq!(
        p.native.pending_param_changes.last().unwrap().sample_offset,
        3
    );
    p.native.pending_param_changes.clear();
    p.calls.mapped_program.store(false, Ordering::Relaxed);
    p.native.refresh_midi_mapping_cache();
    p.native.send_midi_event_at(program(), 3).unwrap();
    let change = p.native.pending_param_changes.last().unwrap();
    assert_eq!(change.id, 42);
    assert_eq!(change.value, 2.0 / 3.0);
    p.native.pending_param_changes.clear();
    assert_eq!(p.native.get_units().unwrap().len(), 1);
    assert_eq!(p.native.selected_unit().unwrap(), Some(0));
    p.native.select_unit(0).unwrap();
    assert!(p.native.program_pitch_names(11, 0).unwrap().is_empty());
    assert_eq!(p.native.note_expressions(0, 0).unwrap().len(), 1);
    p.native
        .send_note_expression(
            crate::midi::NoteId(1),
            crate::midi::NoteExpressionType::Volume,
            0.5,
            0,
        )
        .unwrap();
    let generic = generic_note_expressions();
    for event in generic.iter().cloned() {
        p.native.send_plugin_event(event).unwrap();
    }
    assert!(p
        .native
        .input_events
        .events
        .lock()
        .unwrap()
        .ends_with(&generic));
    p.native.select_program(0, 1).unwrap();
    assert_eq!(p.native.pending_param_changes.last().unwrap().id, 42);
    p.native.pending_param_changes.clear();
    p.native.input_events.clear();
    p.native.note_on(MidiChannel::Ch1, 60, 100, 0).unwrap();
    p.native.input_events.clear();
    p.native.midi_panic().unwrap();
    assert_eq!(p.native.input_events.events.lock().unwrap().len(), 1);
    assert_eq!(p.native.pending_param_changes.len(), MIDI_CHANNEL_COUNT * 3);
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_cache_policy_independent_alternatives_and_stream_interfaces() {
    let mut midi = Probe::new(PluginInterfaceSupport::none().with(InterfaceKind::MidiMapping));
    assert_eq!(midi.calls.snapshot()[2], 0);
    midi.native.send_midi_event(program()).unwrap();
    assert_eq!(midi.native.pending_param_changes.last().unwrap().id, 41);
    midi.native.pending_param_changes.clear();
    midi.calls.mapped_program.store(false, Ordering::Relaxed);
    midi.native.refresh_midi_mapping_cache();
    midi.native.send_midi_event(program()).unwrap();
    assert!(
        midi.native.pending_param_changes.is_empty(),
        "declared but unmapped MIDI remains a legal no-op"
    );
    assert_eq!(midi.calls.snapshot()[2], 0);
    let mut units = Probe::new(PluginInterfaceSupport::none().with(InterfaceKind::UnitInfo));
    assert_eq!(units.calls.snapshot()[0], 0);
    assert_eq!(units.calls.snapshot()[1], 0);
    units.native.send_midi_event(program()).unwrap();
    assert_eq!(units.native.pending_param_changes.last().unwrap().id, 42);
    assert_eq!(units.calls.snapshot()[1], 0);
    for (interface, other) in [
        (InterfaceKind::ProgramListData, InterfaceKind::UnitData),
        (InterfaceKind::UnitData, InterfaceKind::ProgramListData),
    ] {
        let mut streams = Probe::new(PluginInterfaceSupport::none().with(interface));
        match interface {
            InterfaceKind::ProgramListData => {
                assert_eq!(
                    streams.native.get_program_data(11, 0).unwrap(),
                    Some(Vec::new())
                );
                streams.native.set_program_data(11, 0, &[1, 2]).unwrap();
                refused(streams.native.get_unit_data(0), other);
                refused(streams.native.set_unit_data(0, &[1]), other);
                assert!(streams.calls.snapshot()[4] > 0);
                assert_eq!(streams.calls.snapshot()[5], 0);
            }
            InterfaceKind::UnitData => {
                assert_eq!(streams.native.get_unit_data(0).unwrap(), Some(Vec::new()));
                streams.native.set_unit_data(0, &[1, 2]).unwrap();
                refused(streams.native.get_program_data(11, 0), other);
                refused(streams.native.set_program_data(11, 0, &[1]), other);
                assert!(streams.calls.snapshot()[5] > 0);
                assert_eq!(streams.calls.snapshot()[4], 0);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            streams.calls.snapshot()[2],
            0,
            "successful stream writes never query undeclared UnitInfo"
        );
    }
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_parameter_info_witness_observes_program_metadata_before_retirement() {
    use crate::plugin::{NativeEditorEventDrain, RestartSourceError as Failure};
    for (consume, malformed) in [(false, false), (true, false), (true, true)] {
        let policy = if consume {
            PluginInterfaceSupport::none().with(InterfaceKind::UnitInfo)
        } else {
            PluginInterfaceSupport::none().with(InterfaceKind::MidiMapping)
        };
        let mut p = Probe::new(policy);
        p.calls
            .invalid_program_count
            .store(malformed, Ordering::Relaxed);
        let handler = p.native.component_handler.as_ref().unwrap();
        assert!(handler.editor_event_source_status().closed_empty());
        unsafe {
            assert_eq!(handler.restartComponent(16), kResultOk);
        }
        let witness = handler
            .capture_restart_source_witness(p.native.native_editor_owner)
            .unwrap();
        let source = handler.editor_event_source_status();
        let cohort = handler.pending_restart_cohort();
        let calls = p.calls.snapshot();
        assert_eq!(p.native.capture_restart_source_witness(), Ok(witness));
        let handler = p.native.component_handler.as_ref().unwrap();
        assert_eq!(handler.editor_event_source_status(), source);
        assert_eq!(handler.pending_restart_cohort(), cohort);
        assert!(
            matches!(handler.take_editor_events(), NativeEditorEventDrain::Complete { events } if events.len() == 1)
        );
        let source = handler.editor_event_source_status();
        let settled = p.native.settle_restart_source_prefix(witness);
        if malformed {
            assert_eq!(settled, Err(Failure::Unsupported));
            assert_eq!(p.native.pending_restart_cohort(), Some(cohort));
        } else {
            assert_eq!(settled, Ok(crate::plugin::RestartSourceSettlement::Retired));
            assert!(!p.native.pending_restart_cohort().unwrap().pending());
        }
        assert_eq!(p.native.editor_event_source_status().unwrap(), source);
        let after = p.calls.snapshot();
        if consume {
            assert!(after[2] > calls[2]);
        } else {
            assert_eq!(after, calls);
        }
    }
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_program_routes_track_exact_event_bus_channel_and_callback_revision() {
    use crate::plugin::ProgramChangeTarget;
    let p = Probe::new(PluginInterfaceSupport::none().with(InterfaceKind::UnitInfo));
    p.calls
        .multiple_program_units
        .store(true, Ordering::Relaxed);
    let handler = p.native.component_handler.as_ref().unwrap();
    let rows = [
        EventBusActivation {
            role: crate::audio::NativeEventBusRole::Main,
            channel_count: 2,
            active: true,
        },
        EventBusActivation {
            role: crate::audio::NativeEventBusRole::Auxiliary,
            channel_count: 2,
            active: true,
        },
    ];
    let publish =
        || program_routing::refresh(handler, p.native.controller.as_ref(), &rows).unwrap();
    publish();
    let first = handler.snapshot_program_routes().unwrap();
    let root = ProgramChangeTarget {
        param_id: 42,
        program_count: 4,
    };
    let unit = ProgramChangeTarget {
        param_id: 43,
        program_count: 5,
    };
    assert_eq!(first.target(0, 0), Some(root));
    assert_eq!(first.target(0, 1), Some(unit));
    assert_eq!(first.target(1, 0), Some(unit));
    assert_eq!(first.target(1, 1), Some(root));
    assert_eq!(first.target(1, 2), None);
    assert_eq!(root.normalized(3), Some(1.0));
    assert_eq!(root.normalized(4), None);
    assert_eq!(unit.normalized(3), Some(0.75));
    let calls = p.calls.snapshot();
    assert_eq!(
        handler.snapshot_program_routes().unwrap().target(1, 0),
        Some(unit)
    );
    assert_eq!(
        p.calls.snapshot(),
        calls,
        "signal lookup never reaches the controller"
    );
    p.calls.remapped_program_unit.store(true, Ordering::Relaxed);
    unsafe {
        assert_eq!(handler.notifyUnitByBusChange(), kResultOk);
    }
    assert!(
        handler.snapshot_program_routes().is_err(),
        "stale routes may not be reused"
    );
    publish();
    assert_eq!(
        handler.snapshot_program_routes().unwrap().target(1, 0),
        Some(root)
    );
    assert_eq!(
        first.target(1, 0),
        Some(unit),
        "an in-flight block retains its admitted snapshot"
    );
    unsafe {
        assert_eq!(handler.notifyProgramListChange(11, -1), kResultOk);
    }
    assert!(handler.snapshot_program_routes().is_err());
    publish();
    assert_eq!(
        handler.snapshot_program_routes().unwrap().target(0, 1),
        Some(root)
    );
    unsafe {
        assert_eq!(handler.notifyUnitSelection(1), kResultOk);
    }
    handler.acknowledge_observed_unit_notifications();
    assert!(handler.take_host_notifications().is_empty());
}

#[test]
#[ignore = "owned SDK fixture/native Job required; no Process"]
fn native_midi_assignment_restart_rebuilds_the_same_processing_cache() {
    use crate::plugin::PluginProcessingRole;
    let mut p = Probe::new(PluginInterfaceSupport::none().with(InterfaceKind::MidiMapping));
    let calls = p.calls.snapshot();
    {
        let role = p.native.process_fields();
        assert_eq!(
            role.checked_midi_cc_to_parameter(0, 0, 130).unwrap(),
            Some(41)
        );
        assert_eq!(role.checked_midi_cc_to_parameter(0, 0, 7).unwrap(), None);
    }
    assert_eq!(p.calls.snapshot(), calls);
    p.calls.mapped_program.store(false, Ordering::Relaxed);
    let notify = |native: &PluginImpl| {
        let handler = native.component_handler.as_ref().unwrap();
        unsafe {
            assert_eq!(handler.restartComponent(32), kResultOk);
        }
        handler.pending_restart_cohort()
    };
    let previous = notify(&p.native);
    let current = notify(&p.native);
    assert!(!p.native.retire_restart_cohort(previous).unwrap());
    assert_eq!(p.calls.snapshot(), calls);
    assert!(p.native.retire_restart_cohort(current).unwrap());
    assert!(!p.native.pending_restart_cohort().unwrap().pending());
    assert_eq!(
        p.calls.snapshot()[1] - calls[1],
        MIDI_CHANNEL_COUNT * MIDI_CONTROLLER_COUNT
    );
    let calls = p.calls.snapshot();
    {
        let role = p.native.process_fields();
        assert_eq!(role.checked_midi_cc_to_parameter(0, 0, 130).unwrap(), None);
        assert_eq!(
            role.checked_midi_cc_to_parameter(0, 0, 10).unwrap(),
            Some(40)
        );
    }
    assert_eq!(p.calls.snapshot(), calls);
}
