//! Bounded, single-flight browser IPC. Only the supervisor owns the child;
//! UI dispatch never waits on a browser pipe.
use super::{super::provider::WebProvider, source};
use anyhow::{ensure, Result};
use mondrian_extension_runtime::{Process, WebLaunch, Worker as BrowserProcess};
use std::{
    io::{Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// Command index into the host projection and normalized viewport edges.
#[derive(PartialEq, serde::Deserialize)]
pub(super) struct Placement(pub usize, pub [f32; 4], #[serde(default)] pub bool);

#[derive(Default, PartialEq, serde::Deserialize)]
pub(super) struct Layout {
    pub buttons: Vec<Placement>,
    #[serde(default)]
    pub guest: Vec<super::guest::Placement>,
    pub top: f64,
    pub limit: f64,
}

pub(super) struct Reply {
    pub data: Vec<u8>,
    pub layout: Layout,
    pub changes: Option<(super::Uuid, std::ops::Range<u32>)>,
}

pub(super) enum Request {
    Render {
        // Shared only within the host. Never serialized to the browser.
        previous: Option<std::sync::Arc<super::Frame>>,
        size: [u32; 2],
        input: std::sync::Arc<source::Input>,
        style: String,
        visible: Option<std::sync::Arc<[bool]>>,
        ticks: super::Ticks,
    },
    Probe {
        previous: std::sync::Arc<super::Frame>,
        force: bool,
    },
    Scroll {
        size: [u32; 2],
        top: f64,
    },
    Click([[f32; 2]; 2]),
    GuestInput(super::guest::Input),
    #[cfg(test)]
    OfflineCheck {
        port: u16,
        stun_port: u16,
    },
}

impl Request {
    fn exchange(
        &self,
        input: &mut impl Write,
        output: &mut impl Read,
        first: bool,
    ) -> Result<Reply> {
        let expected = match self {
            Self::Render { size, input: model, style, visible, ticks, .. } => {
                serde_json::to_writer(
                    &mut *input,
                    &model.render(*size, style, visible.as_deref(), *ticks, first),
                )?;
                Some(size[0] as usize * size[1] as usize * 4)
            }
            Self::Probe { previous, force } => {
                ensure!(!first, "cannot probe an uninitialized panel");
                serde_json::to_writer(&mut *input, &serde_json::json!({"probe":force}))?;
                Some(previous.size[0] as usize * previous.size[1] as usize * 4)
            }
            Self::Scroll { size, top } => {
                let update = serde_json::json!({"top":top}).to_string();
                serde_json::to_writer(
                    &mut *input,
                    &serde_json::json!({"size":size,"update":update}),
                )?;
                Some(size[0] as usize * size[1] as usize * 4)
            }
            #[cfg(test)]
            Self::OfflineCheck { port, stun_port } => {
                ensure!(first, "offline fixture must be the first document");
                let document = include_str!("offline.html")
                    .replace("STUN_PORT", &stun_port.to_string())
                    .replace("PORT", &port.to_string());
                serde_json::to_writer(
                    &mut *input,
                    &serde_json::json!({"size":[160,120],"document":document,"bridge":include_str!("offline-bridge.js")}),
                )?;
                Some(160 * 120 * 4)
            }
            Self::GuestInput(event) => {
                ensure!(!first, "guest input requires an initialized panel");
                serde_json::to_writer(&mut *input, &serde_json::json!({"guest_input":event}))?;
                None
            }
            Self::Click(click) => {
                serde_json::to_writer(&mut *input, &serde_json::json!({"click":click}))?;
                None
            }
        };
        input.write_all(b"\n")?;
        input.flush()?;
        let mut tag = [0; 4];
        output.read_exact(&mut tag)?;
        ensure!(&tag == b"MWP3", "invalid Web panel frame");
        let mut len = [0; 4];
        output.read_exact(&mut len)?;
        let len = u32::from_le_bytes(len) as usize;
        ensure!(
            !matches!(self, Self::GuestInput(_)) || len == 0,
            "guest input returned a command"
        );
        let unchanged = matches!(self, Self::Probe { force: false, .. }) && len == 0;
        ensure!(
            unchanged || expected.map_or(len <= 128, |n| len == n),
            "unexpected Web panel reply length"
        );
        let mut layout_len = [0; 4];
        output.read_exact(&mut layout_len)?;
        let layout_len = u32::from_le_bytes(layout_len) as usize;
        let layout = if expected.is_some() && !unchanged {
            ensure!(
                (2..=131072).contains(&layout_len),
                "invalid Web layout length"
            );
            let mut bytes = vec![0; layout_len];
            output.read_exact(&mut bytes)?;
            let layout: Layout = serde_json::from_slice(&bytes)?;
            ensure!(
                layout.limit.is_finite() && (0.0..=layout.limit).contains(&layout.top),
                "invalid Web scroll range"
            );
            let items = &layout.buttons;
            ensure!(items.len() <= 256, "too many Web controls");
            ensure!(
                layout.guest.len() <= super::guest::MAX_CONTROLS,
                "too many guest controls"
            );
            for bounds in items
                .iter()
                .map(|Placement(_, bounds, _)| bounds)
                .chain(layout.guest.iter().map(|p| &p.bounds))
            {
                ensure!(
                    bounds.iter().all(|v| (0.0..=1.0).contains(v))
                        && bounds[0] < bounds[2]
                        && bounds[1] < bounds[3],
                    "invalid Web control bounds"
                );
            }
            for (i, p) in layout.guest.iter().enumerate() {
                p.validate()?;
                ensure!(
                    !layout.guest[..i].iter().any(|existing| existing.id == p.id),
                    "duplicate guest control identity"
                );
            }
            layout
        } else {
            ensure!(layout_len == 0, "unexpected Web click geometry");
            Layout::default()
        };
        let mut data = vec![0; len];
        output.read_exact(&mut data)?;
        let changes = match self {
            Self::Render { previous: Some(frame), size, .. } if *size == frame.size => {
                Some((frame.serial, frame.changed_rows(&data)))
            }
            Self::Probe { previous, .. } if !unchanged => {
                Some((previous.serial, previous.changed_rows(&data)))
            }
            _ => None,
        };
        Ok(Reply { data, layout, changes })
    }
}

fn launch(
    profile: &std::path::Path,
    #[cfg(windows)] executable: &std::path::Path,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<BrowserProcess<impl Process + use<>>> {
    #[cfg(target_os = "macos")]
    let executable = crate::app::extension_worker_path()?.with_file_name("mondrian-web-worker");
    #[cfg(target_os = "macos")]
    ensure!(
        executable.is_file(),
        "missing mondrian-web-worker beside the editor"
    );
    Ok(WebLaunch {
        profile,
        #[cfg(windows)]
        executable,
        #[cfg(target_os = "macos")]
        executable: &executable,
        #[cfg(windows)]
        bootstrap: include_str!("electron.cjs"),
        #[cfg(target_os = "linux")]
        bootstrap: include_str!("webkit.py"),
    }
    .spawn_in(super::super::worker_launcher(), cancelled)?)
}

pub(super) struct Worker {
    requests: SyncSender<Request>,
    replies: Receiver<Result<Reply>>,
    // Disconnect for graceful retirement, signal to interrupt a stalled pipe.
    interrupt: SyncSender<()>,
    stopped: Arc<AtomicBool>,
}

pub(super) const MAX_BROWSERS: usize = 2;
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_CAPACITY: usize = 2;

enum Target {
    Guest(Box<WebProvider>),
    Diagnostic(Option<String>),
}

/// Count retiring processes as well as visible ones. Rapid tab/reload cycles
/// must not create an unbounded queue of browser processes and profiles.
#[derive(Default)]
pub(super) struct Supervisors(Vec<thread::JoinHandle<()>>);

impl Supervisors {
    pub fn start(&mut self, binding: WebProvider) -> Result<Option<Worker>> {
        self.start_target(Target::Guest(Box::new(binding)))
    }

    fn start_diagnostic(&mut self, version: Option<String>) -> Result<Option<Worker>> {
        self.start_target(Target::Diagnostic(version))
    }

    fn start_target(&mut self, target: Target) -> Result<Option<Worker>> {
        self.0.retain(|task| !task.is_finished());
        if self.0.len() >= MAX_BROWSERS {
            return Ok(None);
        }
        let (requests, jobs) = mpsc::sync_channel::<Request>(1);
        // There is at most one request in flight. Reserve a second slot for
        // supervisor failure even when a reply is waiting on the UI thread.
        let (responses, replies) = mpsc::sync_channel(REPLY_CAPACITY);
        let (interrupt, closed) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        let task = thread::Builder::new().name("panel-supervisor".into()).spawn(move || {
            let result = supervise(jobs, &responses, closed, target, &stop);
            stop.store(true, Ordering::Release);
            if let Err(error) = result
                && let Err(mpsc::TrySendError::Disconnected(Err(error))) =
                    responses.try_send(Err(error))
            {
                tracing::warn!(%error, "Web panel shutdown failed");
            }
        })?;
        self.0.push(task);
        Ok(Some(Worker { requests, replies, interrupt, stopped }))
    }

    // Window teardown only. The supervisor gives the browser 500 ms to
    // finish. Share one deadline across both, below the exit watchdog.
    pub fn drain(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(900);
        while self.0.iter().any(|t| !t.is_finished()) {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.0.clear();
        true
    }
}

impl Worker {
    pub fn submit(&self, request: Request) -> Result<()> {
        ensure!(!self.stopped.load(Ordering::Acquire), "Web panel retired");
        self.requests
            .try_send(request)
            .map_err(|_| anyhow::anyhow!("browser unavailable"))
    }

    pub fn interrupt(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.interrupt.try_send(());
    }

    pub fn poll(&self) -> Result<Option<Reply>> {
        match self.replies.try_recv() {
            Ok(reply) => {
                let reply = reply?;
                // An already observed exit invalidates the queued reply. A
                // second success is impossible under the single-flight contract.
                match self.replies.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => {
                        ensure!(!self.stopped.load(Ordering::Acquire), "Web panel retired");
                        Ok(Some(reply))
                    }
                    Ok(Err(error)) => Err(error),
                    _ => anyhow::bail!("invalid Web panel session"),
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ensure!(!self.stopped.load(Ordering::Acquire), "Web panel retired");
                Ok(None)
            }
            Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!("browser exited"),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
    }
}

fn supervise(
    jobs: Receiver<Request>,
    responses: &SyncSender<Result<Reply>>,
    closed: Receiver<()>,
    target: Target,
    stopped: &Arc<AtomicBool>,
) -> Result<()> {
    let (binding, diagnostic_version) = match target {
        Target::Guest(binding) => (Some(*binding), None),
        Target::Diagnostic(version) => (None, version),
    };
    #[cfg(not(windows))]
    ensure!(
        diagnostic_version.is_none(),
        "the system Web engine has no selectable archive version"
    );
    if stopped.load(Ordering::Acquire)
        || !matches!(closed.try_recv(), Err(mpsc::TryRecvError::Empty))
    {
        return Ok(());
    }
    match binding {
        Some(WebProvider::Native(binding)) => {
            let lease = binding.materialize(Some(stopped))?;
            if stopped.load(Ordering::Acquire)
                || !matches!(closed.try_recv(), Err(mpsc::TryRecvError::Empty))
            {
                return lease.close();
            }
            let worker = binding.spawn(&lease)?;
            let authority = WebProvider::Native(binding);
            let worker = mondrian_extension_runtime::await_provider_ready(
                worker,
                "web-ui",
                startup_cancelled(&closed, stopped, Some(&authority)),
            )?;
            let result = supervise_io(worker, jobs, responses, closed, Some(authority), stopped);
            result.and(lease.close())
        }
        official => {
            if let Some(binding) = &official {
                binding.authorize()?;
            }
            let dir = tempfile::Builder::new().prefix("mondrian-panel-").tempdir()?;
            #[cfg(windows)]
            let runtime = super::super::official_web_windows::acquire(
                &super::super::storage::path()?,
                match &official {
                    Some(WebProvider::Official { release, .. }) => release.as_deref(),
                    _ => diagnostic_version.as_deref(),
                },
                Some(stopped),
            )?;
            let worker = launch(
                dir.path(),
                #[cfg(windows)]
                &runtime.executable(),
                &mut startup_cancelled(&closed, stopped, official.as_ref()),
            )?;
            let result = supervise_io(worker, jobs, responses, closed, official, stopped);
            result.and(dir.close().map_err(Into::into))
        }
    }
}

fn startup_cancelled<'a>(
    closed: &'a Receiver<()>,
    stopped: &'a AtomicBool,
    authority: Option<&'a WebProvider>,
) -> impl FnMut() -> bool + 'a {
    let mut check_at = Instant::now();
    move || {
        if stopped.load(Ordering::Acquire)
            || !matches!(closed.try_recv(), Err(mpsc::TryRecvError::Empty))
        {
            return true;
        }
        let now = Instant::now();
        if now < check_at {
            return false;
        }
        check_at = now + Duration::from_millis(100);
        authority.is_some_and(|binding| binding.authorize().is_err())
    }
}

fn supervise_io(
    worker: BrowserProcess<impl Process>,
    jobs: Receiver<Request>,
    responses: &SyncSender<Result<Reply>>,
    closed: Receiver<()>,
    binding: Option<WebProvider>,
    stopped: &Arc<AtomicBool>,
) -> Result<()> {
    let BrowserProcess { process: mut child, mut input, mut output } = worker;
    let tx = responses.clone();
    let authority = binding.clone();
    let stop = stopped.clone();
    let io = thread::Builder::new().name("panel-pipe".into()).spawn(move || {
        let mut first = true;
        while !stop.load(Ordering::Acquire) {
            let request = match jobs.recv_timeout(Duration::from_millis(50)) {
                Ok(request) => request,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let response = (|| -> Result<Reply> {
                ensure!(!stop.load(Ordering::Acquire), "Web panel retired");
                if let Some(binding) = &authority {
                    binding.authorize()?;
                }
                ensure!(!stop.load(Ordering::Acquire), "Web panel retired");
                let reply = request.exchange(&mut input, &mut output, first)?;
                if let Some(binding) = &authority {
                    binding.authorize()?;
                }
                ensure!(!stop.load(Ordering::Acquire), "Web panel retired");
                Ok(reply)
            })();
            first = false;
            let failed = response.is_err();
            if tx.try_send(response).is_err() || failed {
                break;
            }
        }
    });
    if let Ok(io) = &io {
        loop {
            match closed.recv_timeout(Duration::from_millis(250)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(()) => {
                    let _ = child.kill();
                    break;
                }
            }
            if let Some(binding) = &binding
                && let Err(error) = binding.authorize()
            {
                let _ = responses.try_send(Err(error));
                let _ = child.kill();
                break;
            }
            match child.status(false) {
                Ok(None) if !io.is_finished() => continue,
                Ok(None) => break,
                _ => {
                    let _ = responses.try_send(Err(anyhow::anyhow!("browser exited")));
                    break;
                }
            }
        }
    }
    stopped.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_millis(500);
    while matches!(child.status(false), Ok(None)) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.status(true);
    io?.join().map_err(|_| anyhow::anyhow!("browser pipe stopped"))?;
    Ok(())
}

// Explicit CLI check only. Exercise the shipped protocol without loading
// installed extensions, editing a project or sending user-supplied markup.
pub(in crate::app_ui::extensions) fn verify_runtime(version: Option<String>) -> Result<()> {
    let mut supervisors = Supervisors::default();
    let worker = supervisors
        .start_diagnostic(version)?
        .expect("fresh supervisor has a free slot");
    let result = verify_panel(&worker);
    if result.is_err() {
        worker.interrupt();
    }
    drop(worker);
    let drained = supervisors.drain();
    result?;
    ensure!(drained, "Web panel shutdown timed out");
    Ok(())
}

fn verify_panel(worker: &Worker) -> Result<()> {
    let exchange = |request| -> Result<Reply> {
        worker.submit(request)?;
        worker.replies.recv_timeout(REQUEST_TIMEOUT)?
    };
    let size = [320, 160];
    for active in [true, false, true] {
        let input = source::Input {
            script: Some(r#"
                window.activate = () => "wrong-world";
                const marker = document.createElement("div");
                marker.style.cssText = "position:fixed;top:0;left:0;width:4px;height:4px;background:rgb(128,128,128);pointer-events:none";
                document.body.append(marker);
            "#.into()),
            nodes: super::markup::Markup::try_from("<button data-command='apply'/><output data-selection=''/>".to_owned())?.nodes,
            css: "body{margin:0}button,output{display:block;width:100%;height:80px;border:0;padding:0;opacity:1;background:black}button:enabled,output:empty{background:lime}".into(),
            locale: "en-US".into(),
            selection: if active { String::new() } else { "<b>测试</b>".into() },
            fields: vec![],
            commands: vec![source::Command { id:"apply".into(), title:"Apply".into(), enabled:active }],
        };
        let reply = exchange(Request::Render {
            previous: None,
            size,
            input: input.into(),
            ticks: None,
            visible: None,
            style: source::style(&mondrian_ui_theme::current_theme(), 1.0),
        })?;
        ensure!(
            matches!(reply.layout.buttons.as_slice(), [Placement(0, [l, t, r, b], false)]
                if *l < 0.5 && *r > 0.5 && *t < 0.25 && *b > 0.25),
            "Web panel button geometry mismatch"
        );
        let color = if active {
            [0, 255, 0, 255]
        } else {
            [0, 0, 0, 255]
        };
        for y in [10, 140] {
            let pos = (y * size[0] as usize + 10) * 4;
            ensure!(
                reply.data[pos..pos + 4] == color,
                "Web panel pixel mismatch"
            );
        }
        ensure!(
            reply.data[..4] == [128, 128, 128, 255],
            "Web guest script did not paint"
        );
        let frame = std::sync::Arc::new(super::Frame {
            key: String::new(),
            serial: super::Uuid::new_v4(),
            size,
            pixels: reply.data,
            layout: reply.layout,
            changes: None,
        });
        let probe = exchange(Request::Probe { previous: frame.clone(), force: true })?;
        ensure!(
            probe.data == frame.pixels && probe.layout == frame.layout,
            "Web probe changed a quiet document"
        );
        let quiet = exchange(Request::Probe { previous: frame, force: false })?;
        ensure!(quiet.data.is_empty(), "quiet Web panel republished a frame");
        let result = exchange(Request::Click([[0.5, 0.25]; 2]))?;
        ensure!(
            result.data == if active { "apply" } else { "" }.as_bytes(),
            "Web panel command mismatch"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exit_invalidates_a_reply_queued_before_the_next_ui_poll() {
        let (requests, _jobs) = mpsc::sync_channel(1);
        let (tx, replies) = mpsc::sync_channel(REPLY_CAPACITY);
        let (interrupt, _closed) = mpsc::sync_channel(1);
        let worker = Worker {
            requests,
            replies,
            interrupt,
            stopped: Arc::new(AtomicBool::new(false)),
        };
        tx.try_send(Ok(Reply {
            changes: None,
            data: b"apply".to_vec(),
            layout: Layout::default(),
        }))
        .unwrap();
        tx.try_send(Err(anyhow::anyhow!("exit"))).unwrap();
        assert!(worker.poll().is_err());
    }

    #[test]
    fn reject_unframed_short_and_oversized_replies_before_use() {
        let click = Request::Click([[0.; 2]; 2]);
        let render = Request::Render {
            previous: None,
            size: [1, 1],
            input: fixture().into(),
            ticks: None,
            visible: None,
            style: String::new(),
        };
        for (request, tag, len, layout, data) in [
            (&click, b"MWP2", 0u32, "", &[][..]),
            (&click, b"MWP1", 0u32, "", &[][..]),
            (&click, b"MWP3", 129, "", &[0u8; 129][..]),
            (&click, b"MWP3", 0, "[]", &[][..]),
            (&render, b"MWP3", 3, "[]", &[0u8; 3][..]),
            (
                &render,
                b"MWP3",
                4,
                r#"{"buttons":[],"top":0,"limit":0}"#,
                &[0u8; 3][..],
            ),
            (
                &render,
                b"MWP3",
                4,
                r#"{"buttons":[[0,[0,0,2,1]]],"top":0,"limit":0}"#,
                &[0u8; 4][..],
            ),
            (
                &render,
                b"MWP3",
                4,
                r#"{"buttons":[[0,[1,0,0,1]]],"top":0,"limit":0}"#,
                &[0u8; 4][..],
            ),
            (
                &render,
                b"MWP3",
                4,
                r#"{"buttons":[],"top":-1,"limit":0}"#,
                &[0u8; 4][..],
            ),
            (
                &render,
                b"MWP3",
                4,
                r#"{"buttons":[],"top":2,"limit":1}"#,
                &[0u8; 4][..],
            ),
        ] {
            let reply = [
                &tag[..],
                &len.to_le_bytes(),
                &(layout.len() as u32).to_le_bytes(),
                layout.as_bytes(),
                data,
            ]
            .concat();
            assert!(request.exchange(&mut Vec::new(), &mut reply.as_slice(), false).is_err());
        }
        let mut reply = &b"MWP3\0\0\0\0\0\0\0\0"[..];
        assert!(click.exchange(&mut Vec::new(), &mut reply, false).unwrap().data.is_empty());
    }
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_keeps_the_last_device_pixel_at_odd_extents() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut supervisors = Supervisors::default();
    let worker = supervisors.start_diagnostic(None).unwrap().unwrap();
    // Keep one document alive through repeated surface replacement. The
    // final pixel moves on every resize, so an old or padded frame fails.
    for size in [[601, 271], [903, 407]].into_iter().cycle().take(64) {
        check_device_edge(&worker, size);
    }
    drop(worker);
    assert!(supervisors.drain());
}

#[cfg(test)]
fn check_device_edge(worker: &Worker, size: [u32; 2]) {
    worker
        .submit(Request::Render {
            previous: None,
            size,
            input: fixture().into(),
            ticks: None,
            visible: None,
            style: source::style(&mondrian_ui_theme::current_theme(), 1.0),
        })
        .unwrap();
    let pixels = worker.replies.recv_timeout(REQUEST_TIMEOUT).unwrap().unwrap().data;
    let row = size[0] as usize * 4;
    let end = pixels.len();
    assert_eq!(end, row * size[1] as usize);
    assert_eq!(pixels[end - 4..], [0, 255, 0, 255]);
    for offset in [end - 8, end - row - 4] {
        let pixel = &pixels[offset..offset + 4];
        // Browser transport is RGBA on GTK and BGRA on the other desktops.
        #[cfg(target_os = "linux")]
        assert_eq!(pixel, [255, 0, 0, 255]);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(pixel, [0, 0, 255, 255]);
    }
}

#[cfg(test)]
fn fixture() -> source::Input {
    source::Input {
        script: None,
        locale: "en-US".into(),
        fields: vec![],
        commands: vec![],
        selection: String::new(),
        nodes: super::markup::Markup::try_from("<div class='edge'></div>".to_owned()).unwrap().nodes,
        css: "body{margin:0;min-height:100vh;background:red}.edge{position:fixed;bottom:0;right:0;width:1px;height:1px;background:lime}".into(),
    }
}

#[test]
fn updates_do_not_transmit_markup_or_interpret_selection_text() {
    let mut input = fixture();
    input.selection = "</script><style> & \u{2028} \"\\测试".into();
    let first = input.render([100, 100], "", None, None, true);
    assert!(!first["document"].as_str().unwrap().contains("<script"));
    assert!(first["bridge"].as_str().unwrap().contains("window.activate"));
    assert!(!first["bridge"].as_str().unwrap().contains("</script>"));
    let next = input.render([101, 100], "", None, None, false);
    assert!(next.get("document").is_none() && next.get("bridge").is_none());
    let state: serde_json::Value = serde_json::from_str(next["update"].as_str().unwrap()).unwrap();
    assert_eq!(state["selection"], input.selection);
    assert!(
        state.get("html").is_none() && state.get("nodes").is_none() && state.get("css").is_none()
    );
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_refreshes_visual_state_and_clicks_without_navigation() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    verify_runtime(None).unwrap();
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_releases_unrelated_pipes_while_rendering() {
    fn has_profile(root: &std::path::Path) -> bool {
        root.read_dir().unwrap().any(|entry| {
            entry.unwrap().file_name().to_string_lossy().starts_with("mondrian-panel-")
        })
    }
    const ISOLATED: &str = "MONDRIAN_TEST_BROWSER_PIPE";
    if std::env::var_os(ISOLATED).is_none() {
        // No parallel tests can inherit the probe. Exercise non-ASCII paths
        // with spaces and verify cleanup outside the child process.
        let root = tempfile::Builder::new().prefix("panel 测试 ").tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(ISOLATED, root.path())
            .env("TMP", root.path())
            .env("TEMP", root.path())
            .env("TMPDIR", root.path())
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!has_profile(root.path()));
        return;
    }
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let (reader, mut writer) = std::io::pipe().unwrap();
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: change only this test's live reader, leaving the writer private.
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
        // SAFETY: the test exclusively owns the handle through launch.
        let ok = unsafe {
            SetHandleInformation(
                reader.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        assert_ne!(ok, 0);
    }
    let mut supervisors = Supervisors::default();
    let worker = supervisors.start_diagnostic(None).unwrap().unwrap();
    verify_panel(&worker).unwrap();
    let root = std::path::PathBuf::from(std::env::var_os(ISOLATED).unwrap());
    assert!(has_profile(&root));
    drop(reader);
    let result = writer.write(&[1]);
    let second = verify_panel(&worker);
    drop(worker);
    assert!(supervisors.drain());
    second.unwrap();
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::BrokenPipe);
}

// Leave the listener open without serving a response. Even an unsuccessful
// HTTP request would have to establish a connection. Check independently of
// DOM error events, which can also mean an ordinary load failure.
#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_blocks_resources_and_navigation_without_document_csp() {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let stun = {
        let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        socket
    };
    let stun_port = stun.local_addr().unwrap().port();
    let mut supervisors = Supervisors::default();
    let worker = supervisors.start_diagnostic(None).unwrap().unwrap();
    let exchange = |worker: &Worker, request| -> Result<Reply> {
        worker.submit(request)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
            if let Some(reply) = worker.poll()? {
                return Ok(reply);
            }
            assert!(Instant::now() < deadline, "browser did not respond");
            thread::sleep(Duration::from_millis(10));
        }
    };
    let click = |worker: &Worker, points| -> Result<String> {
        Ok(String::from_utf8(
            exchange(worker, Request::Click(points))?.data,
        )?)
    };
    let wait_blocked = |worker: &Worker| {
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut stage = click(worker, [[0.5, 0.5]; 2]).unwrap();
        while stage == "pending" && Instant::now() < deadline {
            stage = click(worker, [[0.5, 0.5]; 2]).unwrap();
        }
        assert_eq!(stage, "blocked");
    };
    exchange(&worker, Request::OfflineCheck { port, stun_port }).unwrap();
    wait_blocked(&worker);
    assert_eq!(click(&worker, [[0.5, 0.5]; 2]).unwrap(), "navigate");
    // A cancelled reload may invalidate the renderer's execution context
    // even when the destination cannot load. Retire on that ambiguity.
    // Any reply must instead come from the original still-running document.
    if let Ok(stage) = click(&worker, [[0.5, 0.5]; 2]) {
        assert_eq!(stage, "same");
        for _ in 0..3 {
            thread::sleep(Duration::from_millis(50));
            assert_eq!(click(&worker, [[0.5, 0.5]; 2]).unwrap(), "alive");
        }
    }
    drop(worker);
    assert!(supervisors.drain());

    // Independently exercise an internal blank navigation regardless of
    // the preceding reload outcome. A replacement cannot publish a reply.
    let worker = supervisors.start_diagnostic(None).unwrap().unwrap();
    exchange(&worker, Request::OfflineCheck { port, stun_port }).unwrap();
    if let Ok(stage) = click(&worker, [[0., 0.]; 2]) {
        assert_eq!(stage, "original");
        wait_blocked(&worker);
    }
    // Give both the UDP and TCP ICE attempts time to reach the canary if
    // a browser policy erroneously allowed them.
    thread::sleep(Duration::from_secs(2));
    assert_eq!(
        stun.recv_from(&mut [0; 128]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(worker);
    assert!(supervisors.drain());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
