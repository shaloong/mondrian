//! Owned CLAP ABI callthrough and real Unix readiness, not third-party qualification.
use super::*;
use clack_extensions::posix_fd::{FdFlags, HostPosixFd, PluginPosixFd, PluginPosixFdImpl};
use clack_host::prelude::{HostInfo, PluginEntry};
use clack_plugin::extensions::prelude::{
    Extension, ExtensionImplementation, PluginExtensionSide, RawExtension,
    RawExtensionImplementation,
};
use clack_plugin::prelude::{
    DefaultPluginFactory, HostMainThreadHandle, HostSharedHandle, Plugin, PluginDescriptor,
    PluginError, PluginExtensions, PluginMainThread, SinglePluginEntry,
};
use std::{
    io::{Read, Write},
    os::{fd::AsRawFd, unix::net::UnixStream},
    sync::atomic::{AtomicUsize, Ordering as AuditOrdering},
    thread::ThreadId,
};

static FIRST: AtomicUsize = AtomicUsize::new(0);
static SECOND: AtomicUsize = AtomicUsize::new(0);
static RETIRED: AtomicUsize = AtomicUsize::new(0);

struct FdProbe;
struct FdMain<'a> {
    host: HostMainThreadHandle<'a>,
    creator: ThreadId,
    read: [UnixStream; 2],
    _write: [UnixStream; 2],
}

impl Plugin for FdProbe {
    type Shared<'a> = ();
    type MainThread<'a> = FdMain<'a>;
    type AudioProcessor<'a> = ();
    fn declare_extensions(builder: &mut PluginExtensions<Self>, _: Option<&()>) {
        builder.register::<PluginPosixFd>();
    }
}

impl DefaultPluginFactory for FdProbe {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("org.mondrian.test.posix-fd", "Owned POSIX FD")
    }
    fn new_shared(_: HostSharedHandle<'_>) -> Result<(), PluginError> {
        Ok(())
    }
    fn new_main_thread<'a>(
        host: HostMainThreadHandle<'a>,
        _: &'a (),
    ) -> Result<FdMain<'a>, PluginError> {
        let (read0, mut write0) = UnixStream::pair().unwrap();
        let (read1, mut write1) = UnixStream::pair().unwrap();
        let fd = host.get_extension::<HostPosixFd>().expect("actual host extension table");
        // The plugin-side wrapper passes these actual bits through the C ABI.
        // Unknown flags must not be silently truncated into an accepted watch.
        assert!(fd
            .register_fd(
                &host,
                read0.as_raw_fd(),
                FdFlags::from_bits_retain(u32::MAX)
            )
            .is_err());
        assert!(fd.modify_fd(&host, read0.as_raw_fd(), FdFlags::READ).is_err());
        fd.register_fd(&host, read0.as_raw_fd(), FdFlags::READ).unwrap();
        fd.register_fd(&host, read1.as_raw_fd(), FdFlags::READ).unwrap();
        write0.write_all(b"a").unwrap();
        write1.write_all(b"b").unwrap();
        Ok(FdMain {
            host,
            creator: std::thread::current().id(),
            read: [read0, read1],
            _write: [write0, write1],
        })
    }
}

impl<'a> PluginMainThread<'a, ()> for FdMain<'a> {}
impl PluginPosixFdImpl for FdMain<'_> {
    fn on_fd(&self, fd: std::os::fd::RawFd, flags: FdFlags) {
        assert_eq!(
            std::thread::current().id(),
            self.creator,
            "physical main owner"
        );
        assert_eq!(flags, FdFlags::READ);
        let extension = self.host.get_extension::<HostPosixFd>().unwrap();
        let mut byte = [0];
        if fd == self.read[0].as_raw_fd() {
            (&self.read[0]).read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"a");
            FIRST.fetch_add(1, AuditOrdering::SeqCst);
            // Readiness already contains fd1. Its old delivery must not be
            // mistaken for this freshly registered incarnation of the same fd.
            extension.unregister_fd(&self.host, self.read[1].as_raw_fd()).unwrap();
            extension
                .register_fd(&self.host, self.read[1].as_raw_fd(), FdFlags::READ)
                .unwrap();
        } else {
            assert_eq!(fd, self.read[1].as_raw_fd());
            (&self.read[1]).read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"b");
            SECOND.fetch_add(1, AuditOrdering::SeqCst);
        }
    }
}

impl Drop for FdMain<'_> {
    fn drop(&mut self) {
        assert_eq!(std::thread::current().id(), self.creator);
        let extension = self.host.get_extension::<HostPosixFd>().unwrap();
        for socket in &self.read {
            extension.unregister_fd(&self.host, socket.as_raw_fd()).unwrap();
            RETIRED.fetch_add(1, AuditOrdering::SeqCst);
        }
        // Owned UnixStream fields close only after these host borrows retire.
    }
}

#[test]
fn actual_clap_fd_callbacks_keep_main_owner_and_recheck_reentrant_registration_tokens() {
    FIRST.store(0, AuditOrdering::SeqCst);
    SECOND.store(0, AuditOrdering::SeqCst);
    RETIRED.store(0, AuditOrdering::SeqCst);
    let control = ClapHostShared::new();
    let entry =
        PluginEntry::load_from_clack::<SinglePluginEntry<FdProbe>>(c"/test/posix-fd").unwrap();
    let info = HostInfo::new(
        "FD contract host",
        "Mondrian",
        "https://mondrian.invalid",
        "0.0.0",
    )
    .unwrap();
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| control.clone().with_native_logs().unwrap(),
        |shared| ClapHostMainThread::new(shared),
        &entry,
        c"org.mondrian.test.posix-fd",
        &info,
    )
    .unwrap();
    service_main_tick(&control, &mut instance).unwrap();
    assert_eq!(FIRST.load(AuditOrdering::SeqCst), 1);
    assert_eq!(
        SECOND.load(AuditOrdering::SeqCst),
        0,
        "revoked readiness cannot enter the replacement"
    );
    service_main_tick(&control, &mut instance).unwrap();
    assert_eq!(FIRST.load(AuditOrdering::SeqCst), 1);
    assert_eq!(SECOND.load(AuditOrdering::SeqCst), 1);
    service_main_tick(&control, &mut instance).unwrap();
    assert_eq!(
        SECOND.load(AuditOrdering::SeqCst),
        1,
        "drained socket is no longer ready"
    );
    drop(instance);
    assert_eq!(RETIRED.load(AuditOrdering::SeqCst), 2);
}

#[derive(Clone, Copy)]
struct MissingCallback;
struct MissingCallbackProbe;
// SAFETY: this deliberately incomplete, permanently live table has the exact
// official extension identifier/layout. The host must refuse its missing entry.
unsafe impl Extension for MissingCallback {
    const IDENTIFIERS: &[&std::ffi::CStr] =
        &[clap_sys::ext::posix_fd_support::CLAP_EXT_POSIX_FD_SUPPORT];
    type ExtensionSide = PluginExtensionSide;
    unsafe fn from_raw(_: RawExtension<Self::ExtensionSide>) -> Self {
        Self
    }
}
static MISSING_CALLBACK: clap_sys::ext::posix_fd_support::clap_plugin_posix_fd_support =
    clap_sys::ext::posix_fd_support::clap_plugin_posix_fd_support { on_fd: None };
// SAFETY: the static table above has a permanent lifetime and exact ABI.
unsafe impl ExtensionImplementation<MissingCallbackProbe> for MissingCallback {
    const IMPLEMENTATION: RawExtensionImplementation =
        RawExtensionImplementation::new(&MISSING_CALLBACK);
}
impl Plugin for MissingCallbackProbe {
    type Shared<'a> = ();
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
    fn declare_extensions(builder: &mut PluginExtensions<Self>, _: Option<&()>) {
        builder.register::<MissingCallback>();
    }
}
impl DefaultPluginFactory for MissingCallbackProbe {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("org.mondrian.test.missing-fd", "Missing FD callback")
    }
    fn new_shared(_: HostSharedHandle<'_>) -> Result<(), PluginError> {
        Ok(())
    }
    fn new_main_thread<'a>(host: HostMainThreadHandle<'a>, _: &'a ()) -> Result<(), PluginError> {
        let (read, _write) = UnixStream::pair().unwrap();
        let extension = host.get_extension::<HostPosixFd>().unwrap();
        assert!(extension.register_fd(&host, read.as_raw_fd(), FdFlags::READ).is_err());
        Ok(())
    }
}

#[test]
fn present_extension_without_on_fd_cannot_register_a_watch() {
    let control = ClapHostShared::new();
    let entry = PluginEntry::load_from_clack::<SinglePluginEntry<MissingCallbackProbe>>(
        c"/test/missing-fd",
    )
    .unwrap();
    let info = HostInfo::new(
        "FD contract host",
        "Mondrian",
        "https://mondrian.invalid",
        "0.0.0",
    )
    .unwrap();
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| control.clone().with_native_logs().unwrap(),
        |shared| ClapHostMainThread::new(shared),
        &entry,
        c"org.mondrian.test.missing-fd",
        &info,
    )
    .unwrap();
    assert!(!instance.access_handler(|handler| handler.posix_fds.has_registrations()));
    service_main_tick(&control, &mut instance).unwrap();
}
