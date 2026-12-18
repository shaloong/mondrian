//! Counted COM parameter queries and ingress; no DLL, DSP or whole-heap qualification.
use super::*;
use crate::controller_parameters::{ControllerParameterQueryFrame, ControllerParameterRef};
use vst3::Class;

struct Probe {
    count: i32,
    skip: Option<i32>,
    calls: Vec<(&'static str, u32)>,
    title: [u16; 128],
    units: [u16; 128],
    value: f64,
    full_writable: bool,
    on_set: Option<Arc<dyn Fn(u32, f64) + Send + Sync>>,
    replenish_mirrors: usize,
}
impl Probe {
    fn new() -> Self {
        let mut title = [0; 128];
        title[..4].copy_from_slice(&[71, 97, 105, 110]);
        let mut units = [0; 128];
        units[..2].copy_from_slice(&[100, 66]);
        Self {
            count: 2,
            skip: Some(0),
            calls: Vec::with_capacity(2 * 1024 + 2),
            title,
            units,
            value: 0.25,
            full_writable: false,
            on_set: None,
            replenish_mirrors: 0,
        }
    }
}
struct Controller(Arc<Mutex<Probe>>);
impl Class for Controller {
    type Interfaces = (IEditController,);
}
impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _: *mut FUnknown) -> tresult {
        panic!("query cannot initialize")
    }
    unsafe fn terminate(&self) -> tresult {
        panic!("query cannot terminate")
    }
}
impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, _: *mut IBStream) -> tresult {
        panic!("query cannot restore")
    }
    unsafe fn setState(&self, _: *mut IBStream) -> tresult {
        panic!("query cannot restore")
    }
    unsafe fn getState(&self, _: *mut IBStream) -> tresult {
        panic!("query cannot capture")
    }
    unsafe fn getParameterCount(&self) -> i32 {
        let mut p = self.0.lock().unwrap();
        p.calls.push(("count", 0));
        p.count
    }
    unsafe fn getParameterInfo(&self, index: i32, info: *mut ParameterInfo) -> tresult {
        let mut p = self.0.lock().unwrap();
        p.calls.push(("info", index as u32));
        if p.skip == Some(index) {
            return kResultFalse;
        }
        *info = std::mem::zeroed();
        (*info).id = 100 + index as u32;
        (*info).title = p.title;
        (*info).units = p.units;
        (*info).defaultNormalizedValue = -0.0;
        (*info).stepCount = 0;
        (*info).flags = if p.full_writable {
            if index % 2 == 0 {
                ParameterInfo_::ParameterFlags_::kCanAutomate
            } else {
                0
            }
        } else {
            ParameterInfo_::ParameterFlags_::kCanAutomate
                | ParameterInfo_::ParameterFlags_::kIsReadOnly
                | (1 << 30)
        };
        kResultOk
    }
    unsafe fn getParamNormalized(&self, id: u32) -> f64 {
        let mut p = self.0.lock().unwrap();
        p.calls.push(("value", id));
        p.value
    }
    unsafe fn setParamNormalized(&self, id: u32, value: f64) -> tresult {
        let callback = {
            let mut p = self.0.lock().unwrap();
            p.calls.push(("set", id));
            p.value = value;
            let callback = (p.replenish_mirrors != 0)
                .then(|| p.on_set.clone())
                .flatten();
            p.replenish_mirrors = p.replenish_mirrors.saturating_sub(1);
            callback
        };
        if let Some(callback) = callback {
            callback(id, value);
        }
        kResultOk
    }
    unsafe fn normalizedParamToPlain(&self, _: u32, _: f64) -> f64 {
        panic!("metadata cannot convert")
    }
    unsafe fn plainParamToNormalized(&self, _: u32, _: f64) -> f64 {
        panic!("metadata cannot convert")
    }
    unsafe fn getParamStringByValue(&self, _: u32, _: f64, _: *mut String128) -> tresult {
        panic!("metadata cannot format")
    }
    unsafe fn getParamValueByString(&self, _: u32, _: *mut TChar, _: *mut f64) -> tresult {
        panic!("metadata cannot parse")
    }
    unsafe fn setComponentHandler(&self, _: *mut IComponentHandler) -> tresult {
        panic!("query cannot rebind")
    }
    unsafe fn createView(&self, _: FIDString) -> *mut IPlugView {
        panic!("query cannot open")
    }
}
fn attach(plugin: &mut PluginImpl) -> Arc<Mutex<Probe>> {
    let probe = Arc::new(Mutex::new(Probe::new()));
    plugin.controller = ComWrapper::new(Controller(Arc::clone(&probe))).to_com_ptr();
    probe
}
fn assert_row(dense: usize, row: ControllerParameterRef<'_>, owned: &[Parameter]) {
    let expected = &owned[dense];
    assert_eq!(row.id(), expected.id);
    assert!(row.title_matches(&expected.name));
    assert!(
        char::decode_utf16(row.units_utf16().iter().take_while(|c| **c != 0).copied())
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .eq(expected.unit.chars())
    );
    assert_eq!(row.normalized().to_bits(), expected.value.to_bits());
    assert_eq!(
        row.default_normalized().to_bits(),
        expected.default.to_bits()
    );
    assert_eq!(row.step_count(), expected.step_count);
    assert_eq!(row.flags(), expected.flags);
    assert_eq!(row.can_automate(), expected.can_automate);
    assert_eq!(row.is_read_only(), expected.is_read_only);
}

pub(super) fn compatibility(plugin: &mut PluginImpl) {
    let probe = attach(plugin);
    plugin.deferred_controller_sync.push((101, 0.75)).unwrap();
    let owned = plugin.get_all_parameters().unwrap();
    assert_eq!(owned.len(), 1);
    assert_eq!(owned[0].id, 101);
    let expected = probe.lock().unwrap().calls.clone();
    assert_eq!(
        expected,
        [
            ("set", 101),
            ("count", 0),
            ("info", 0),
            ("info", 1),
            ("value", 101)
        ]
    );
    assert!(plugin.deferred_controller_sync.is_empty());
    probe.lock().unwrap().calls.clear();
    plugin.deferred_controller_sync.push((101, 0.75)).unwrap();
    let mut seen = 0;
    assert_eq!(
        plugin
            .visit_parameters_bounded(
                1024,
                &mut ControllerParameterQueryFrame::default(),
                &mut |dense, row| {
                    assert_eq!(dense, seen);
                    seen += 1;
                    assert_row(dense, row, &owned);
                }
            )
            .unwrap(),
        1
    );
    assert_eq!(seen, 1);
    assert_eq!(probe.lock().unwrap().calls, expected);
    assert!(plugin.deferred_controller_sync.is_empty());
    // Failed INFO is skipped only by compatibility enumeration; keep the
    // strict author API's independent rejection and no-drain policy unchanged.
    assert!(plugin
        .visit_controller_parameters_bounded(
            1024,
            &mut ControllerParameterQueryFrame::default(),
            &mut |_, _| Ok(())
        )
        .is_err());
    for title in [[0xd800; 128], [0; 128], [0x03a9; 128]] {
        {
            let mut p = probe.lock().unwrap();
            p.title = title;
            p.units = [0xdfff; 128];
            p.value = f64::NAN;
            p.calls.clear();
        }
        let owned = plugin.get_all_parameters().unwrap();
        assert!(owned[0].value.is_nan());
        let expected = probe.lock().unwrap().calls.clone();
        probe.lock().unwrap().calls.clear();
        assert_eq!(
            plugin
                .visit_parameters_bounded(
                    1024,
                    &mut ControllerParameterQueryFrame::default(),
                    &mut |dense, row| assert_row(dense, row, &owned)
                )
                .unwrap(),
            1
        );
        assert_eq!(probe.lock().unwrap().calls, expected);
    }
    let controller = plugin.controller.take();
    let before = probe.lock().unwrap().calls.len();
    assert!(plugin.get_all_parameters().unwrap().is_empty());
    assert_eq!(
        plugin
            .visit_parameters_bounded(
                1024,
                &mut ControllerParameterQueryFrame::default(),
                &mut |_, _| panic!("missing controller")
            )
            .unwrap(),
        0
    );
    assert_eq!(probe.lock().unwrap().calls.len(), before);
    plugin.controller = controller;
    {
        let mut p = probe.lock().unwrap();
        p.count = -1;
        p.calls.clear();
    }
    assert!(plugin.get_all_parameters().unwrap().is_empty());
    assert_eq!(
        plugin
            .visit_parameters_bounded(
                1024,
                &mut ControllerParameterQueryFrame::default(),
                &mut |_, _| panic!("negative count")
            )
            .unwrap(),
        0
    );
    assert_eq!(probe.lock().unwrap().calls, [("count", 0), ("count", 0)]);
}

fn pending_values(plugin: &PluginImpl) -> Vec<(u32, i32, u64)> {
    plugin
        .pending_param_changes
        .iter()
        .map(|p| (p.id, p.sample_offset, p.value.to_bits()))
        .collect()
}

pub(super) fn owner_service_leaves_concurrent_mirrors_for_later_turns(plugin: &mut PluginImpl) {
    let probe = attach(plugin);
    let replenishments = plugin.deferred_controller_sync.capacity() + 1;
    let (request, requests) = std::sync::mpsc::sync_channel(1);
    let (ack, acknowledged) = std::sync::mpsc::sync_channel(1);
    let acknowledged = Mutex::new(acknowledged);
    {
        let mut p = probe.lock().unwrap();
        p.replenish_mirrors = replenishments;
        p.on_set = Some(Arc::new(move |id, value| {
            request.send((id, value)).unwrap();
            acknowledged
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap();
        }));
    }
    let queue = &plugin.deferred_controller_sync;
    queue.push((7, 0.5)).unwrap();
    thread::scope(|scope| {
        let producer = scope.spawn(move || {
            for _ in 0..replenishments {
                let (id, value) = requests
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                queue.push((id + 1, value * 0.5)).unwrap();
                ack.send(()).unwrap();
            }
        });
        let mut expected = 0.5_f64;
        for turn in 0..=replenishments {
            let before = probe.lock().unwrap().calls.len();
            let admitted = queue.len();
            plugin.drain_deferred_controller_sync();
            let p = probe.lock().unwrap();
            assert_eq!(
                p.calls.len() - before,
                admitted,
                "one full-owner service cannot consume a concurrently replenished suffix"
            );
            assert_eq!(
                p.calls.last(),
                Some(&("set", 7 + u32::try_from(turn).unwrap()))
            );
            assert_eq!(p.value.to_bits(), expected.to_bits());
            assert_eq!(queue.len(), usize::from(turn < replenishments));
            expected *= 0.5;
        }
        producer.join().unwrap();
    });
}

pub(super) fn coherent_queries_refuse_replenished_controller_input(plugin: &mut PluginImpl) {
    type Read = fn(&PluginImpl) -> Result<()>;
    let reads: [Read; 5] = [
        |p| p.get_parameter(7).map(|_| ()),
        |p| p.get_all_parameters().map(|_| ()),
        |p| p.format_parameter(7, 0.5).map(|_| ()),
        |p| p.save_state().map(|_| ()),
        |p| {
            p.visit_parameters_bounded(
                2,
                &mut ControllerParameterQueryFrame::default(),
                &mut |_, _| {},
            )
            .map(|_| ())
        },
    ];
    for read in reads {
        let probe = attach(plugin);
        let (request, requests) = std::sync::mpsc::sync_channel(1);
        let (ack, acknowledged) = std::sync::mpsc::sync_channel(1);
        let acknowledged = Mutex::new(acknowledged);
        {
            let mut p = probe.lock().unwrap();
            p.replenish_mirrors = 1;
            p.on_set = Some(Arc::new(move |id, value| {
                request.send((id, value)).unwrap();
                acknowledged
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
            }));
        }
        let queue = &plugin.deferred_controller_sync;
        queue.push((7, 0.5)).unwrap();
        thread::scope(|scope| {
            let producer = scope.spawn(move || {
                let (id, value) = requests
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap();
                queue.push((id + 1, value * 0.5)).unwrap();
                ack.send(()).unwrap();
            });
            assert!(matches!(
                read(plugin),
                Err(Error::NativeParameter(
                    NativeParameterError::ControllerPending
                ))
            ));
            assert_eq!(
                probe.lock().unwrap().calls,
                [("set", 7)],
                "no query or state writer may run on an incomplete mirror"
            );
            assert_eq!(queue.len(), 1);
            plugin.drain_deferred_controller_sync();
            assert!(queue.is_empty());
            assert_eq!(probe.lock().unwrap().calls, [("set", 7), ("set", 8)]);
            assert_eq!(probe.lock().unwrap().value, 0.25);
            producer.join().unwrap();
        });
    }
}

pub(super) fn capture_and_restore_preserve_pending_controller_input(plugin: &mut PluginImpl) {
    let probe = attach(plugin);
    plugin.deferred_controller_sync.push((7, 0.5)).unwrap();
    assert!(
        !plugin.pending_processor_parameter_input().unwrap(),
        "delivered DSP input and pending controller input are distinct facts"
    );
    let (capture, operations) =
        crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
            plugin.capture_author_state_bounded(1024, 3 * 1024)
        });
    assert!(matches!(capture, Err(crate::configuration_capture::ConfigurationCaptureError::PendingControllerSynchronization)));
    assert_eq!(operations, 0);
    // These invalid bytes prove the pending gate precedes both decoding and
    // native state/lifecycle calls, without a synthetic successful restore.
    let (restore, operations) =
        crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
            plugin.load_state_with_context(&[], &StateContext::default())
        });
    assert!(matches!(
        restore,
        Err(Error::NativeParameter(
            NativeParameterError::ControllerPending
        ))
    ));
    assert_eq!(operations, 0);
    assert_eq!(plugin.deferred_controller_sync.len(), 1);
    assert!(probe.lock().unwrap().calls.is_empty());
    plugin.drain_deferred_controller_sync();
    assert!(plugin.deferred_controller_sync.is_empty());
    assert_eq!(probe.lock().unwrap().calls, [("set", 7)]);
}

pub(super) fn full_owner_pending_query_preserves_source_and_storage(plugin: &mut PluginImpl) {
    let probe = attach(plugin);
    plugin.component_handler = Some(ComWrapper::new(ComponentHandler::new(Arc::new(
        Mutex::new(Vec::with_capacity(MAX_PENDING_PARAM_CHANGES)),
    ))));
    let handler = plugin.component_handler.as_ref().unwrap();
    // SAFETY: these are actual same-thread callbacks on the retained host COM
    // object. Querying controller input cannot consume this separate source.
    unsafe {
        assert_eq!(handler.beginEdit(7), kResultOk);
        assert_eq!(handler.performEdit(7, 0.5), kResultOk);
        assert_eq!(handler.endEdit(7), kResultOk);
    }
    let source = plugin.editor_event_source_status().unwrap();
    let expected = [(7, 0.5), (8, 0.75)];
    for pending in [false, true] {
        assert!(plugin.deferred_controller_sync.is_empty());
        if pending {
            for value in expected {
                plugin.deferred_controller_sync.push(value).unwrap();
            }
        }
        let before = (
            plugin.deferred_controller_sync.len(),
            plugin.pending_param_changes.as_ptr(),
            plugin.pending_param_changes.capacity(),
        );
        let (result, operations) =
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                plugin.pending_controller_parameter_input()
            });
        assert_eq!(result.unwrap(), pending);
        assert_eq!(
            operations, 0,
            "read-only full-owner pending query must not borrow boxed roles"
        );
        assert_eq!(plugin.editor_event_source_status().unwrap(), source);
        assert_eq!(
            (
                plugin.deferred_controller_sync.len(),
                plugin.pending_param_changes.as_ptr(),
                plugin.pending_param_changes.capacity(),
            ),
            before
        );
        assert!(probe.lock().unwrap().calls.is_empty());
        let original_owner = plugin.control_thread;
        plugin.control_thread = thread::spawn(|| thread::current().id()).join().unwrap();
        let refused = plugin.pending_controller_parameter_input();
        plugin.control_thread = original_owner;
        assert!(refused.is_err(), "a different control owner must refuse");
        assert_eq!(plugin.editor_event_source_status().unwrap(), source);
        assert_eq!(plugin.deferred_controller_sync.len(), before.0);
        assert!(probe.lock().unwrap().calls.is_empty());
        if pending {
            for value in expected {
                assert_eq!(plugin.deferred_controller_sync.pop(), Some(value));
            }
        }
    }
}

pub(super) fn input_refusals_and_boundary_acceptance(plugin: &mut PluginImpl) {
    use crate::plugin::PluginProcessingRole;
    let probe = attach(plugin);
    plugin.pending_param_changes = Vec::with_capacity(MAX_PENDING_PARAM_CHANGES);
    for scoped in [false, true] {
        let queue = |plugin: &mut PluginImpl, value, offset| {
            if scoped {
                plugin.process_fields().queue_parameter_at(7, value, offset)
            } else {
                plugin.set_parameter_at(7, value, offset)
            }
        };
        plugin.pending_param_changes.clear();
        plugin
            .pending_param_changes
            .resize_with(MAX_PENDING_PARAM_CHANGES, || ParameterChange {
                id: 3,
                value: 0.375,
                sample_offset: 0,
            });
        let storage = (
            plugin.pending_param_changes.as_ptr(),
            plugin.pending_param_changes.capacity(),
        );
        let pending = pending_values(plugin);
        probe.lock().unwrap().value = 0.125;
        probe.lock().unwrap().calls.clear();
        let (result, operations) =
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                queue(plugin, 0.75, 0)
            });
        assert!(
            matches!(
                result,
                Err(Error::NativeParameter(NativeParameterError::InputCapacity))
            ),
            "a full DSP input must refuse, never accept and drop"
        );
        assert_eq!(operations, 0, "bounded admission refusal must not allocate");
        assert_eq!(pending_values(plugin), pending);
        assert_eq!(probe.lock().unwrap().value, 0.125);
        assert!(probe.lock().unwrap().calls.is_empty());
        assert!(plugin.deferred_controller_sync.is_empty());

        plugin.pending_param_changes.clear();
        for (value, offset) in [
            (f64::NAN, 0),
            (f64::INFINITY, 0),
            (f64::NEG_INFINITY, 0),
            (-0.125, 0),
            (1.125, 0),
            (0.5, -1),
        ] {
            let (result, operations) =
                crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                    queue(plugin, value, offset)
                });
            assert!(
                result.is_err(),
                "invalid normalized value/offset must refuse"
            );
            assert_eq!(operations, 0);
            assert!(plugin.pending_param_changes.is_empty());
            assert!(plugin.deferred_controller_sync.is_empty());
            assert!(probe.lock().unwrap().calls.is_empty());
            assert_eq!(probe.lock().unwrap().value, 0.125);
        }
        plugin
            .pending_param_changes
            .resize_with(MAX_PENDING_PARAM_CHANGES - 1, || ParameterChange {
                id: 3,
                value: 0.375,
                sample_offset: 0,
            });
        let (result, operations) =
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                queue(plugin, 0.625, 3)
            });
        result.unwrap();
        assert_eq!(operations, 0);
        assert_eq!(
            plugin.pending_param_changes.len(),
            MAX_PENDING_PARAM_CHANGES
        );
        assert_eq!(
            pending_values(plugin).last(),
            Some(&(7, 3, 0.625_f64.to_bits()))
        );
        assert_eq!(
            (
                plugin.pending_param_changes.as_ptr(),
                plugin.pending_param_changes.capacity()
            ),
            storage
        );
        if scoped {
            assert!(
                probe.lock().unwrap().calls.is_empty(),
                "processing role cannot call the controller"
            );
            assert_eq!(plugin.deferred_controller_sync.pop(), Some((7, 0.625)));
        } else {
            assert_eq!(probe.lock().unwrap().calls, [("set", 7)]);
            assert_eq!(probe.lock().unwrap().value, 0.625);
        }
        assert!(plugin.deferred_controller_sync.is_empty());
        probe.lock().unwrap().calls.clear();
    }
}

pub(super) fn deferred_input_backpressure_and_order(plugin: &mut PluginImpl) {
    use crate::plugin::PluginProcessingRole;
    let probe = attach(plugin);
    plugin.pending_param_changes = Vec::with_capacity(MAX_PENDING_PARAM_CHANGES);
    let retained = (0..plugin.deferred_controller_sync.capacity())
        .map(|id| (u32::try_from(id).unwrap(), 0.25))
        .collect::<Vec<_>>();
    for scoped in [false, true] {
        for &point in &retained {
            plugin.deferred_controller_sync.push(point).unwrap();
        }
        let (result, operations) = if scoped {
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                plugin.process_fields().queue_parameter_at(9, 0.75, 0)
            })
        } else {
            // The public path must defer actual off-main input too.
            thread::scope(|scope| {
                scope
                    .spawn(|| {
                        crate::internal::data_exchange::measure_host_allocator_operations_for_test(
                            || plugin.set_parameter_at(9, 0.75, 0),
                        )
                    })
                    .join()
                    .unwrap()
            })
        };
        assert!(
            matches!(
                result,
                Err(Error::NativeParameter(
                    NativeParameterError::ControllerCapacity
                ))
            ),
            "controller backpressure cannot discard an accepted earlier parameter"
        );
        assert_eq!(operations, 0);
        assert!(plugin.pending_param_changes.is_empty());
        assert!(probe.lock().unwrap().calls.is_empty());
        assert_eq!(plugin.deferred_controller_sync.len(), retained.len());
        for &point in &retained {
            assert_eq!(plugin.deferred_controller_sync.pop(), Some(point));
        }
    }
    // Older DSP values must precede a newer explicit control edit.
    plugin.deferred_controller_sync.push((7, 0.25)).unwrap();
    plugin.set_parameter_at(9, 0.75, 0).unwrap();
    assert!(plugin.deferred_controller_sync.is_empty());
    assert_eq!(probe.lock().unwrap().calls, [("set", 7), ("set", 9)]);
    assert_eq!(probe.lock().unwrap().value, 0.75);
    assert_eq!(pending_values(plugin), [(9, 0, 0.75_f64.to_bits())]);
}

pub(super) fn bounds_and_allocations(plugin: &mut PluginImpl) {
    let probe = attach(plugin);
    {
        let mut p = probe.lock().unwrap();
        p.count = 1024;
        p.skip = None;
    }
    let mut frame = ControllerParameterQueryFrame::default();
    // The COM trace is preallocated. One original observer records Rust host
    // allocator operations only, without a second allocator or SDK-heap claim.
    for mismatch in [false, true] {
        probe.lock().unwrap().calls.clear();
        let mut seen = 0;
        let mut matches = true;
        let (result, operations) =
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                plugin.visit_parameters_bounded(1024, &mut frame, &mut |dense, row| {
                    assert_eq!(dense, seen);
                    seen += 1;
                    matches &= row.id() == 100 + dense as u32 + u32::from(mismatch);
                    assert!(row.title_matches("Gain"));
                    assert_eq!(row.normalized().to_bits(), 0.25_f64.to_bits());
                    assert!(row.can_automate() && row.is_read_only());
                    assert_eq!(row.flags() & (1 << 30), 1 << 30);
                })
            });
        assert_eq!(result.unwrap(), 1024);
        assert_eq!(seen, 1024);
        assert_eq!(matches, !mismatch);
        assert_eq!(
            operations, 0,
            "successful scan and legal mismatch retain no metadata containers"
        );
        let expected = std::iter::once(("count", 0))
            .chain((0..1024).flat_map(|index| [("info", index), ("value", 100 + index)]))
            .collect::<Vec<_>>();
        assert_eq!(probe.lock().unwrap().calls, expected);
    }
    for count in [1025, 2855] {
        {
            let mut p = probe.lock().unwrap();
            p.count = count;
            p.skip = Some(0);
            p.calls.clear();
        }
        plugin.deferred_controller_sync.push((101, 0.75)).unwrap();
        let mut seen = 0;
        let error = plugin
            .visit_parameters_bounded(1024, &mut frame, &mut |_, _| seen += 1)
            .unwrap_err();
        assert!(matches!(error, Error::InvalidParameter(detail)
            if detail == format!("native parameter count exceeds admitted bound: reported={count} maximum=1024")));
        assert_eq!(seen, 0);
        assert_eq!(
            probe.lock().unwrap().calls,
            [("set", 101), ("count", 0)],
            "original drain precedes the single count; no INFO/value query after over-limit rejection"
        );
        assert!(plugin.deferred_controller_sync.is_empty());
    }
    // The product's complete initial-directory policy is independently bounded
    // from callers that deliberately keep the original 1024 limit above.
    let maximum = crate::initial_parameter_input::MAX_INITIAL_PARAMETERS;
    for count in [2855, 4096] {
        {
            let mut p = probe.lock().unwrap();
            p.count = count;
            p.skip = None;
            p.full_writable = true;
            p.value = 0.625;
            p.calls.clear();
            p.calls.reserve(2 * count as usize + 2);
        }
        let mut seen = 0;
        let mut nonautomatable = 0;
        let (result, operations) =
            crate::internal::data_exchange::measure_host_allocator_operations_for_test(|| {
                plugin.visit_parameters_bounded(maximum, &mut frame, &mut |dense, row| {
                    assert_eq!(dense, seen);
                    assert_eq!(row.id(), 100 + dense as u32);
                    assert!(!row.is_read_only());
                    assert_eq!(row.can_automate(), dense % 2 == 0);
                    assert_eq!(row.normalized().to_bits(), 0.625_f64.to_bits());
                    nonautomatable += usize::from(!row.can_automate());
                    seen += 1;
                })
            });
        assert_eq!(result.unwrap(), count as usize);
        assert_eq!(seen, count as usize);
        assert_eq!(
            nonautomatable,
            count as usize / 2,
            "nonautomatable writable rows cannot be filtered"
        );
        assert_eq!(
            operations, 0,
            "trace and one query frame were prepared before observation"
        );
        let expected = std::iter::once(("count", 0))
            .chain((0..count as u32).flat_map(|index| [("info", index), ("value", 100 + index)]))
            .collect::<Vec<_>>();
        assert_eq!(probe.lock().unwrap().calls, expected);
    }
    for count in [4097, i32::MAX] {
        {
            let mut p = probe.lock().unwrap();
            p.count = count;
            p.skip = Some(0);
            p.calls.clear();
        }
        plugin.deferred_controller_sync.push((101, 0.75)).unwrap();
        let mut seen = 0;
        let error = plugin
            .visit_parameters_bounded(maximum, &mut frame, &mut |_, _| seen += 1)
            .unwrap_err();
        assert!(
            matches!(error, Error::InvalidParameter(detail) if detail == format!("native parameter count exceeds admitted bound: reported={count} maximum=4096"))
        );
        assert_eq!(seen, 0);
        assert_eq!(
            probe.lock().unwrap().calls,
            [("set", 101), ("count", 0)],
            "over-limit native count must precede every Info/value/visitor"
        );
        assert!(plugin.deferred_controller_sync.is_empty());
    }
}
