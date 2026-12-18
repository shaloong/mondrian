//! Owned raw ABI controls for public instance admission and partial construction.
//! These are SDK lifecycle controls, not foreign-plugin compatibility evidence.

use clack_host::entry::EntryDescriptor;
use clack_host::prelude::*;
use clap_sys::factory::plugin_factory::clap_plugin_factory;
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{CLAP_PROCESS_CONTINUE, clap_process};
use clap_sys::version::CLAP_VERSION;
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Missing {
    None,
    Init,
    Destroy,
    Activate,
    Deactivate,
    Start,
    Stop,
    Reset,
    Process,
    Extension,
    Main,
}

struct Audit {
    missing: Missing,
    init_ok: bool,
    panic_notification: bool,
    entry_live: AtomicBool,
    entry_ends: AtomicUsize,
    init_calls: AtomicUsize,
    notify_calls: AtomicUsize,
    destroy_calls: AtomicUsize,
    native_drops: AtomicUsize,
    bad_destroy_order: AtomicBool,
    outstanding: AtomicPtr<Native>,
}

thread_local! {
    // Only entry/factory and main-thread destruction use this owned context.
    // The raw plugin carries its own Arc; no callback borrows a moved Rust value.
    static CURRENT: RefCell<Option<Arc<Audit>>> = const { RefCell::new(None) };
}
static NEXT: AtomicUsize = AtomicUsize::new(0);

fn current() -> Arc<Audit> {
    CURRENT.with(|slot| slot.borrow().as_ref().expect("owned entry context").clone())
}

#[repr(C)]
struct Native {
    raw: clap_plugin,
    audit: Arc<Audit>,
}
impl Drop for Native {
    fn drop(&mut self) {
        self.audit.native_drops.fetch_add(1, Ordering::SeqCst);
    }
}

const DESCRIPTOR: clap_plugin_descriptor = clap_plugin_descriptor {
    clap_version: CLAP_VERSION,
    id: c"org.mondrian.owned.callback-admission".as_ptr(),
    name: c"Owned callback admission".as_ptr(),
    vendor: ptr::null(),
    url: ptr::null(),
    manual_url: ptr::null(),
    support_url: ptr::null(),
    version: ptr::null(),
    description: ptr::null(),
    features: ptr::null(),
};

/// # Safety
/// `plugin` is the live first field of the fixture's `Native`, on its main thread.
unsafe extern "C" fn native_init(plugin: *const clap_plugin) -> bool {
    // SAFETY: Factory returns the first field of a live, owned Native allocation.
    let native = unsafe { &*plugin.cast::<Native>() };
    native.audit.init_calls.fetch_add(1, Ordering::SeqCst);
    native.audit.init_ok
}
/// # Safety
/// Called once on the fixture thread with its outstanding factory allocation,
/// before entry retirement. No processing or callback may retain that allocation.
unsafe extern "C" fn native_destroy(plugin: *const clap_plugin) {
    let audit = current();
    audit.destroy_calls.fetch_add(1, Ordering::SeqCst);
    let expected = audit.outstanding.swap(ptr::null_mut(), Ordering::SeqCst);
    if expected.is_null() || !ptr::eq(expected.cast::<clap_plugin>().cast_const(), plugin) {
        audit.bad_destroy_order.store(true, Ordering::SeqCst);
        return;
    }
    if !audit.entry_live.load(Ordering::SeqCst) {
        audit.bad_destroy_order.store(true, Ordering::SeqCst);
    }
    // SAFETY: The factory transferred exactly this Box, and the atomic swap
    // disarmed its only raw owner before this callback can be entered again.
    unsafe { drop(Box::from_raw(expected)) };
}
/// # Safety
/// Called on an initialized, inactive instance. This admission-only stub reads no pointers.
unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
    true
}
/// # Safety
/// Called after processing has stopped. The fixture holds no audio resources.
unsafe extern "C" fn deactivate(_: *const clap_plugin) {}
/// # Safety
/// Called on an activated instance. The fixture has no processor state to acquire.
unsafe extern "C" fn start(_: *const clap_plugin) -> bool {
    true
}
/// # Safety
/// Called after processing starts. The fixture has no processor state to release.
unsafe extern "C" fn stop(_: *const clap_plugin) {}
/// # Safety
/// Called on an activated instance without concurrent processing. The fixture has no audio history.
unsafe extern "C" fn reset(_: *const clap_plugin) {}
/// # Safety
/// Called during processing. This admission-only stub does not dereference either pointer.
unsafe extern "C" fn process(_: *const clap_plugin, _: *const clap_process) -> i32 {
    CLAP_PROCESS_CONTINUE
}
/// # Safety
/// Called while the instance is live. No extension is provided and neither pointer is read.
unsafe extern "C" fn extension(_: *const clap_plugin, _: *const c_char) -> *const c_void {
    ptr::null()
}
/// # Safety
/// Called on the initialized instance's main thread. No callback state is retained.
unsafe extern "C" fn on_main(_: *const clap_plugin) {}

/// # Safety
/// The fixture context must be installed on this thread with no outstanding instance.
/// Returned storage is owned until `native_destroy`, or post-assertion fixture cleanup.
unsafe extern "C" fn create(
    _: *const clap_plugin_factory,
    _: *const clap_host,
    _: *const c_char,
) -> *const clap_plugin {
    let audit = current();
    let mut raw = clap_plugin {
        desc: &DESCRIPTOR,
        plugin_data: ptr::null_mut(),
        init: Some(native_init),
        destroy: Some(native_destroy),
        activate: Some(activate),
        deactivate: Some(deactivate),
        start_processing: Some(start),
        stop_processing: Some(stop),
        reset: Some(reset),
        process: Some(process),
        get_extension: Some(extension),
        on_main_thread: Some(on_main),
    };
    match audit.missing {
        Missing::None => {}
        Missing::Init => raw.init = None,
        Missing::Destroy => raw.destroy = None,
        Missing::Activate => raw.activate = None,
        Missing::Deactivate => raw.deactivate = None,
        Missing::Start => raw.start_processing = None,
        Missing::Stop => raw.stop_processing = None,
        Missing::Reset => raw.reset = None,
        Missing::Process => raw.process = None,
        Missing::Extension => raw.get_extension = None,
        Missing::Main => raw.on_main_thread = None,
    }
    let owned = Box::into_raw(Box::new(Native {
        raw,
        audit: audit.clone(),
    }));
    audit.outstanding.store(owned, Ordering::SeqCst);
    owned.cast::<clap_plugin>()
}
/// # Safety
/// Called through the live static factory. The pointer is not dereferenced.
unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    1
}
/// # Safety
/// Called through the live static factory. Returned descriptor storage is static.
unsafe extern "C" fn descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    if index == 0 { &DESCRIPTOR } else { ptr::null() }
}
static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(count),
    get_plugin_descriptor: Some(descriptor),
    create_plugin: Some(create),
};
/// # Safety
/// The fixture context must be installed on this thread until entry retirement.
/// The unused path is not dereferenced.
unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    current().entry_live.store(true, Ordering::SeqCst);
    true
}
/// # Safety
/// Called once on the fixture thread after all instance and entry aliases are dropped.
unsafe extern "C" fn entry_deinit() {
    let audit = current();
    audit.entry_live.store(false, Ordering::SeqCst);
    audit.entry_ends.fetch_add(1, Ordering::SeqCst);
}
/// # Safety
/// `id` is a valid NUL-terminated string for this call, while the entry is initialized.
unsafe extern "C" fn factory(id: *const c_char) -> *const c_void {
    // SAFETY: Clack passes a valid NUL-terminated factory identifier.
    if unsafe { CStr::from_ptr(id) } == c"clap.plugin-factory" {
        (&FACTORY as *const clap_plugin_factory).cast()
    } else {
        ptr::null()
    }
}

struct Fixture(Arc<Audit>);
impl Fixture {
    fn new(missing: Missing, init_ok: bool, panic_notification: bool) -> Self {
        let audit = Arc::new(Audit {
            missing,
            init_ok,
            panic_notification,
            entry_live: AtomicBool::new(false),
            entry_ends: AtomicUsize::new(0),
            init_calls: AtomicUsize::new(0),
            notify_calls: AtomicUsize::new(0),
            destroy_calls: AtomicUsize::new(0),
            native_drops: AtomicUsize::new(0),
            bad_destroy_order: AtomicBool::new(false),
            outstanding: AtomicPtr::new(ptr::null_mut()),
        });
        CURRENT.with(|slot| assert!(slot.replace(Some(audit.clone())).is_none()));
        Self(audit)
    }
    fn entry(&self) -> PluginEntry {
        let descriptor = Box::new(EntryDescriptor {
            clap_version: CLAP_VERSION,
            init: Some(entry_init),
            deinit: Some(entry_deinit),
            get_factory: Some(factory),
        });
        let path = CString::new(format!(
            "/owned/callback-admission-{}",
            NEXT.fetch_add(1, Ordering::SeqCst)
        ))
        .unwrap();
        // SAFETY: The boxed provider pins the descriptor until deinit. All ABI
        // bodies are owned, typed and callable; selected null fields are the
        // deliberate malformed input. Fixture outlives every entry/instance.
        unsafe { PluginEntry::load_from(descriptor, &path) }.unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let orphan = self.0.outstanding.swap(ptr::null_mut(), Ordering::SeqCst);
        if !orphan.is_null() {
            // SAFETY: Failed old-code controls, or a missing native destroy,
            // can leave the fixture-owned allocation. Reclaim it only after
            // assertions; this does not count as a native destroy or a pass.
            unsafe { drop(Box::from_raw(orphan)) };
        }
        CURRENT.with(|slot| {
            slot.replace(None);
        });
    }
}

struct Host;
struct Shared(Arc<Audit>);
struct Main(Arc<Audit>);
impl HostHandlers for Host {
    type Shared<'a> = Shared;
    type MainThread<'a> = Main;
    type AudioProcessor<'a> = ();
}
impl SharedHandler<'_> for Shared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}
impl MainThreadHandler<'_> for Main {
    fn initialized(&self, _: InitializedPluginHandle<'_>) {
        self.0.notify_calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            !self.0.panic_notification,
            "owned initialized notification panic"
        );
    }
}
fn instance(
    fixture: &Fixture,
    entry: &PluginEntry,
) -> Result<PluginInstance<Host>, PluginInstanceError> {
    let info = HostInfo::new("Owned admission", "Mondrian", "https://example.test", "1").unwrap();
    PluginInstance::<Host>::new(
        |_| Shared(fixture.0.clone()),
        |shared| Main(shared.0.clone()),
        entry,
        c"org.mondrian.owned.callback-admission",
        &info,
    )
}
fn assert_missing(missing: Missing) {
    let fixture = Fixture::new(missing, true, false);
    let entry = fixture.entry();
    let result = instance(&fixture, &entry);
    let accepted = result.is_ok();
    let error = result.as_ref().err().copied();
    drop(result);
    assert!(
        !accepted,
        "required callback {missing:?} was silently accepted"
    );
    assert_eq!(fixture.0.notify_calls.load(Ordering::SeqCst), 0);
    let expected = match missing {
        Missing::Init => PluginInstanceError::NullInitFunction,
        Missing::Destroy => PluginInstanceError::NullDestroyFunction,
        Missing::Activate => PluginInstanceError::NullActivateFunction,
        Missing::Deactivate => PluginInstanceError::NullDeactivateFunction,
        Missing::Start => PluginInstanceError::NullStartProcessingFunction,
        Missing::Stop => PluginInstanceError::NullStopProcessingFunction,
        Missing::Reset => PluginInstanceError::NullResetFunction,
        Missing::Process => PluginInstanceError::NullProcessFunction,
        Missing::Extension => PluginInstanceError::NullGetExtensionFunction,
        Missing::Main => PluginInstanceError::NullOnMainThreadFunction,
        Missing::None => unreachable!("a missing callback is required"),
    };
    assert_eq!(error, Some(expected));
    if missing != Missing::Destroy {
        assert_eq!(fixture.0.destroy_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.0.native_drops.load(Ordering::SeqCst), 1);
    } else {
        // No destructor means the host cannot reclaim foreign memory. Refuse
        // before init; the owned fixture reclaims its orphan after assertions.
        assert_eq!(fixture.0.init_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.0.destroy_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.0.native_drops.load(Ordering::SeqCst), 0);
    }
    assert!(!fixture.0.bad_destroy_order.load(Ordering::SeqCst));
    drop(entry);
    assert_eq!(fixture.0.entry_ends.load(Ordering::SeqCst), 1);
}

#[test]
fn missing_init_cannot_publish_initialized_instance() {
    assert_missing(Missing::Init);
}
#[test]
fn missing_reset_cannot_publish_initialized_instance() {
    assert_missing(Missing::Reset);
}
#[test]
fn core_callback_holes_are_refused_with_original_owner_cleanup() {
    for missing in [
        Missing::Destroy,
        Missing::Activate,
        Missing::Deactivate,
        Missing::Start,
        Missing::Stop,
        Missing::Process,
        Missing::Extension,
        Missing::Main,
    ] {
        assert_missing(missing);
    }
}
#[test]
fn initialized_notification_panic_destroys_native_instance_before_entry_retirement() {
    let fixture = Fixture::new(Missing::None, true, true);
    let entry = fixture.entry();
    let result = catch_unwind(AssertUnwindSafe(|| instance(&fixture, &entry)));
    assert!(result.is_err(), "owned host notification must be reached");
    assert_eq!(fixture.0.init_calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.0.notify_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.0.destroy_calls.load(Ordering::SeqCst),
        1,
        "native ownership must already be armed before host initialized notification"
    );
    assert_eq!(fixture.0.native_drops.load(Ordering::SeqCst), 1);
    assert!(!fixture.0.bad_destroy_order.load(Ordering::SeqCst));
    drop(entry);
    assert_eq!(fixture.0.entry_ends.load(Ordering::SeqCst), 1);
}
#[test]
fn valid_and_init_refused_instances_settle_exactly_once() {
    for init_ok in [true, false] {
        let fixture = Fixture::new(Missing::None, init_ok, false);
        let entry = fixture.entry();
        let result = instance(&fixture, &entry);
        assert_eq!(result.is_ok(), init_ok);
        if init_ok {
            drop(entry);
            assert!(fixture.0.entry_live.load(Ordering::SeqCst));
            assert_eq!(fixture.0.entry_ends.load(Ordering::SeqCst), 0);
            drop(result);
        } else {
            assert!(matches!(
                result,
                Err(PluginInstanceError::InstantiationFailed)
            ));
            drop(result);
            drop(entry);
        }
        assert_eq!(fixture.0.init_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.0.notify_calls.load(Ordering::SeqCst),
            usize::from(init_ok)
        );
        assert_eq!(fixture.0.destroy_calls.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.0.native_drops.load(Ordering::SeqCst), 1);
        assert!(!fixture.0.bad_destroy_order.load(Ordering::SeqCst));
        assert_eq!(fixture.0.entry_ends.load(Ordering::SeqCst), 1);
    }
}
