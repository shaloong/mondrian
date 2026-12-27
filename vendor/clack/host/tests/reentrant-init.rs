//! Tests that host callbacks can be called re-entrantly during init via get_extension

use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, PluginTimerImpl, TimerId};
use clack_host::prelude::*;
use clack_plugin::prelude::*;
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const NESTED_INIT_CHILD: &str = "CLACK_NESTED_INIT_CHILD";

thread_local! {
    static NESTED_HOST: Cell<Option<std::ptr::NonNull<clap_sys::host::clap_host>>> =
        const { Cell::new(None) };
}

struct MyPlugin;

impl Plugin for MyPlugin {
    type AudioProcessor<'a> = ();
    type Shared<'a> = ();
    type MainThread<'a> = MyPluginMainThread;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, shared: Option<&Self::Shared<'_>>) {
        assert!(shared.is_none()); // These extension queries happen inside init.
        if let Some(host) = NESTED_HOST.take() {
            println!("entered nested host extension lookup");
            // SAFETY: new_main_thread installs this pointer only for the synchronous
            // host lookup below. The same host still owns it during this callback.
            let extension = unsafe {
                host.as_ref().get_extension.unwrap()(
                    host.as_ptr(),
                    clap_sys::ext::timer_support::CLAP_EXT_TIMER_SUPPORT.as_ptr(),
                )
            };
            assert!(
                !extension.is_null(),
                "nested host extension lookup must succeed"
            );
        }
        builder.register::<PluginTimer>();
    }
}

struct MyPluginMainThread;

impl PluginMainThread<'_, ()> for MyPluginMainThread {}

impl PluginTimerImpl for MyPluginMainThread {
    fn on_timer(&self, timer_id: TimerId) {
        assert_eq!(timer_id, TimerId(5));
    }
}

impl DefaultPluginFactory for MyPlugin {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new("my.plugin", "My plugin")
    }

    fn new_shared(_host: HostSharedHandle<'_>) -> Result<Self::Shared<'_>, PluginError> {
        Ok(())
    }

    fn new_main_thread(
        host: HostMainThreadHandle,
        _shared: &(),
    ) -> Result<MyPluginMainThread, PluginError> {
        if std::env::var_os(NESTED_INIT_CHILD).is_some() {
            NESTED_HOST.set(Some(std::ptr::NonNull::from(host.as_raw())));
        }
        let timer: Option<HostTimer> = host.get_extension();
        NESTED_HOST.set(None);
        let timer = timer.unwrap();
        let timer_id = timer.register_timer(&host, 1_000)?;
        assert_eq!(timer_id, TimerId(5));
        Ok(MyPluginMainThread)
    }
}

struct MyHost;

impl HostHandlers for MyHost {
    type Shared<'a> = MyHostShared<'a>;
    type MainThread<'a> = MyHostMainThread<'a>;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder.register::<HostTimer>();
    }
}

struct MyHostShared<'a> {
    init: OnceLock<InitializingPluginHandle<'a>>,
}

impl<'a> SharedHandler<'a> for MyHostShared<'a> {
    fn initializing(&self, instance: InitializingPluginHandle<'a>) {
        if std::env::var_os(NESTED_INIT_CHILD).is_some() {
            assert!(instance.get_extension::<PluginTimer>().is_some());
        }
        assert!(
            self.init.set(instance).is_ok(),
            "initializing publishes once per instance"
        );
    }

    fn request_restart(&self) {
        unimplemented!()
    }
    fn request_process(&self) {
        unimplemented!()
    }
    fn request_callback(&self) {
        unimplemented!()
    }
}

struct MyHostMainThread<'a> {
    shared: &'a MyHostShared<'a>,
    timer_registered: Cell<bool>,
}

impl<'a> MainThreadHandler<'a> for MyHostMainThread<'a> {
    fn initialized(&self, _instance: InitializedPluginHandle<'a>) {}
}

impl HostTimerImpl for MyHostMainThread<'_> {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        assert_eq!(period_ms, 1000);

        let handle = self
            .shared
            .init
            .get()
            .expect("Initializing should have been called already!");

        handle
            .get_extension::<PluginTimer>()
            .expect("Plugin should implement Timer extension!");

        self.timer_registered.set(true);
        Ok(TimerId(5))
    }

    fn unregister_timer(&self, _timer_id: TimerId) -> Result<(), HostError> {
        unimplemented!()
    }
}

#[test]
fn can_call_host_methods_during_init() {
    let host = HostInfo::new("host", "host", "host", "1.0").unwrap();

    let entry = PluginEntry::load_from_clack::<SinglePluginEntry<MyPlugin>>(c"/my/plugin").unwrap();
    let instance = PluginInstance::<MyHost>::new(
        |_| MyHostShared {
            init: OnceLock::new(),
        },
        |shared| MyHostMainThread {
            shared,
            timer_registered: false.into(),
        },
        &entry,
        c"my.plugin",
        &host,
    )
    .unwrap();

    // Timer should have already been registered by the plugin during init().
    assert!(instance.access_handler(|h| h.timer_registered.get()));
}

#[test]
fn plugin_extension_can_reenter_the_host_during_init() {
    if std::env::var_os(NESTED_INIT_CHILD).is_some() {
        can_call_host_methods_during_init();
        return;
    }

    // Bound a regression in the initialization lock before it can hang the test suite.
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "plugin_extension_can_reenter_the_host_during_init",
            "--nocapture",
        ])
        .env(NESTED_INIT_CHILD, "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let output = child.wait_with_output().unwrap();
            assert!(
                status.success(),
                "{status}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("entered nested host extension lookup")
            );
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "nested host extension lookup stalled initialization: {}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
