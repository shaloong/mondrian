//! Opt-in conformance measurement of the same trusted fixture in an ordinary
//! private process and an authorized, confined Provider instance.
use super::super::provider::NativeBinding;
use mondrian_extension_runtime::{batch, provider_compute, script, Layout, Process, Worker};
use std::{
    cell::Cell,
    io,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

struct OrdinaryChild(Child);

impl Process for OrdinaryChild {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        if blocking {
            self.0.wait().map(Some)
        } else {
            self.0.try_wait()
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        self.0.kill()
    }
}

impl Drop for OrdinaryChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

fn ordinary_spawn(image: &Path) -> io::Result<Worker<OrdinaryChild>> {
    let (stdin, input) = io::pipe()?;
    let (output, stdout) = io::pipe()?;
    let mut command = Command::new(image);
    command
        .current_dir(image.parent().expect("private benchmark image directory"))
        .env_clear()
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::null());
    // Match the native launcher's minimal Windows loader environment. The
    // ordinary control intentionally lacks only the OS confinement boundary.
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
        command
            .env("PATH", Path::new(&root).join("System32"))
            .env("SystemRoot", &root)
            .env("windir", root);
        for key in ["LOCALAPPDATA", "USERPROFILE", "TEMP", "TMP"] {
            command.env(key, std::env::var_os(key).ok_or(io::ErrorKind::NotFound)?);
        }
    }
    let process = command.spawn()?;
    Ok(Worker { process: OrdinaryChild(process), input, output })
}

const METRICS: [&str; 7] = [
    "private_materialization",
    "spawn_call",
    "provider_roundtrip",
    "worker_greeting",
    "compute_cpu",
    "compute_wall",
    "roundtrip_outside_compute",
];

struct Sample {
    durations: [Duration; METRICS.len()],
    checksum: u64,
}

fn execute<P: Process>(
    materialize: Duration,
    launch: impl FnOnce() -> io::Result<Worker<P>>,
    authorize: impl Fn() -> bool + Sync,
) -> Sample {
    let (first, second) = (
        batch::Time::new(0, 1).unwrap(),
        batch::Time::new(1, 24).unwrap(),
    );
    let rows = [
        batch::Clip {
            scale: Some([2., 3.]),
            timing: batch::Timing { timeline_start: Some(first), ..Default::default() },
            ..Default::default()
        },
        batch::Clip {
            scale: Some([4., 5.]),
            timing: batch::Timing { timeline_start: Some(second), ..Default::default() },
            ..Default::default()
        },
    ];
    let values: Vec<f32> = rows.iter().flat_map(|r| r.pack()).collect();
    let timing = rows.map(|row| row.timing);
    let layout = Layout::BatchV1 {
        reads: batch::SCALE | batch::START,
        writes: batch::SCALE,
    };
    let spawn_call = Cell::new(Duration::ZERO);
    let start = Instant::now();
    let reply = provider_compute::run(
        || {
            let begin = Instant::now();
            let worker = launch()?;
            spawn_call.set(begin.elapsed());
            Ok(worker)
        },
        provider_compute::Program::Script("benchmark"),
        layout,
        &values,
        &timing,
        &AtomicBool::new(false),
        authorize,
    )
    .expect("controlled native benchmark");
    let roundtrip = start.elapsed();
    let script::Reply::Completed { values, output } = reply else {
        panic!("benchmark fixture rejected identical input");
    };
    assert_eq!(
        values,
        [0., 0., 2., 3., 0., 0., 0., 0., 0., 0., 2., 3., 0., 0., 0., 0.]
    );
    let parts: Vec<_> = output.split(':').collect();
    assert_eq!(parts.len(), 5);
    assert_eq!(parts[0], "bench");
    let number = |i: usize| parts[i].parse::<u64>().unwrap();
    let cpu = Duration::from_nanos(number(1));
    let wall = Duration::from_nanos(number(2));
    assert!(!cpu.is_zero() && !wall.is_zero());
    Sample {
        durations: [
            materialize,
            spawn_call.get(),
            roundtrip,
            Duration::from_nanos(number(3)),
            cpu,
            wall,
            roundtrip.saturating_sub(wall),
        ],
        checksum: number(4),
    }
}

pub(super) fn measure(binding: &NativeBinding, source: &Path) {
    let ordinary = || {
        let start = Instant::now();
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join(source.file_name().unwrap());
        std::fs::copy(source, &image).unwrap();
        let materialize = start.elapsed();
        execute(materialize, || ordinary_spawn(&image), || true)
    };
    let confined = || {
        let start = Instant::now();
        let lease = binding.materialize(None).unwrap();
        let materialize = start.elapsed();
        execute(
            materialize,
            || binding.spawn(&lease).map_err(io::Error::other),
            || binding.authorize().is_ok(),
        )
    };
    const SAMPLES: usize = 20;
    let mut a = Vec::with_capacity(SAMPLES);
    let mut b = Vec::with_capacity(SAMPLES);
    for i in 0..SAMPLES + 3 {
        let (plain, sand) = if i % 2 == 0 {
            (ordinary(), confined())
        } else {
            let sand = confined();
            (ordinary(), sand)
        };
        assert_eq!(
            plain.checksum, sand.checksum,
            "sandbox changed pure computation"
        );
        if i >= 3 {
            a.push(plain);
            b.push(sand);
        }
    }
    assert!(a.iter().chain(&b).all(|s| s.checksum == a[0].checksum));
    for (index, metric) in METRICS.iter().enumerate() {
        let stats = |samples: &[Sample]| {
            let mut times: Vec<f64> =
                samples.iter().map(|s| s.durations[index].as_secs_f64() * 1000.).collect();
            times.sort_by(f64::total_cmp);
            let median = (times[SAMPLES / 2 - 1] + times[SAMPLES / 2]) * 0.5;
            (median, times[(SAMPLES * 95).div_ceil(100) - 1])
        };
        let (am, ap) = stats(&a);
        let (bm, bp) = stats(&b);
        eprintln!("native-isolation {metric} samples={SAMPLES} ordinary_ms={am:.3}/{ap:.3} confined_ms={bm:.3}/{bp:.3}");
    }
}
