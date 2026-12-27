#[test]
#[ignore = "requires release product, official Basic bundle and explicit OpenFX perf receipt/budget"]
fn official_basic_production_resident_steady_frame_performance_gate() {
    use sha2::Digest;
    use std::time::Instant;

    if cfg!(debug_assertions) {
        panic!("frame-budget qualification requires --release");
    }
    assert!(
        std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_MODE").is_none(),
        "use untouched official Basic, with no SessionProbe behavior"
    );
    let integer = |name: &str| -> u32 { std::env::var(name).expect(name).parse().expect(name) };
    let width = integer("MONDRIAN_OPENFX_PERF_WIDTH");
    let height = integer("MONDRIAN_OPENFX_PERF_HEIGHT");
    OpenFxFilterSession::storage(width, height)
        .expect("dimensions must be admitted before source allocation")
        .active_peak_bytes();
    let rate_num = integer("MONDRIAN_OPENFX_PERF_FPS_NUM");
    let rate_den = integer("MONDRIAN_OPENFX_PERF_FPS_DEN");
    let stage_percent = integer("MONDRIAN_OPENFX_PERF_STAGE_BUDGET_PERCENT");
    let count = integer("MONDRIAN_OPENFX_PERF_FRAMES");
    let warmup = integer("MONDRIAN_OPENFX_PERF_WARMUP");
    assert!(rate_num > 0 && rate_den > 0 && (1..=100).contains(&stage_percent));
    assert!((200..=10_000).contains(&count) && (16..=1000).contains(&warmup));
    let frame_budget_ns = 1_000_000_000_u64 * u64::from(rate_den) / u64::from(rate_num);
    let stage_budget_ns =
        u64::try_from(u128::from(frame_budget_ns) * u128::from(stage_percent) / 100)
            .expect("stage budget must be representable");
    assert!(stage_budget_ns > 0);
    let machine_path = PathBuf::from(
        std::env::var_os("MONDRIAN_NATIVE_PERF_CONTEXT").expect("machine/build receipt path"),
    );
    let context: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&machine_path).expect("read machine/build receipt"))
            .expect("machine/build receipt JSON");
    assert_eq!(context["schema_version"], 1);
    assert_eq!(context["machine"]["cpu_identity_and_ram_available"], true);
    assert_eq!(context["build"]["profile"], "release");
    assert!(context["build"]["commands"]
        .as_array()
        .is_some_and(|commands| !commands.is_empty()));
    assert!(context["build"]["rustc_verbose"]
        .as_str()
        .is_some_and(|value| !value.is_empty()));
    let hash = |path: &Path| -> String {
        format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(path).expect("receipt identity"))
        )
    };
    let worktree =
        PathBuf::from(std::env::var_os("MONDRIAN_PERF_WORKTREE").expect("receipt worktree"));
    assert!(worktree.is_absolute() && worktree.is_dir());
    assert_eq!(
        hash(&worktree.join("Cargo.lock")),
        context["build"]["cargo_lock_sha256"]
    );
    let transcript =
        Path::new(context["build"]["transcript"]["path"].as_str().expect("build transcript path"));
    assert_eq!(hash(transcript), context["build"]["transcript"]["sha256"]);
    let sources = context["source_receipts"].as_array().expect("source receipts");
    assert!(!sources.is_empty());
    for source in sources {
        let path = Path::new(source["path"].as_str().expect("relative source path"));
        assert!(
            path.components().all(|part| matches!(part, std::path::Component::Normal(_))),
            "source receipt must stay inside the worktree"
        );
        assert_eq!(
            hash(&worktree.join(path)),
            source["sha256"],
            "source changed after the build receipt"
        );
    }
    for required in [
        "crates/mondrian-app/src/openfx_host.rs",
        "crates/mondrian-app/src/openfx_host/resident.rs",
        "crates/mondrian-app/native/openfx/host/render.cpp",
        "crates/mondrian-app/tests/openfx_host.rs",
        "crates/mondrian-app/tests/support/openfx_resident_performance.rs",
    ] {
        assert!(
            sources.iter().any(|source| source["path"] == required),
            "source receipt missing {required}"
        );
    }
    if let Some(external) = context["external_source_receipts"].as_array() {
        for source in external {
            let path = Path::new(source["path"].as_str().expect("external source path"));
            assert!(path.is_absolute(), "external receipt path must be explicit");
            assert_eq!(
                hash(path),
                source["sha256"],
                "reference source changed after the build receipt"
            );
        }
    }
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic binary"),
    );
    let test_executable = std::env::current_exe().expect("current test executable");
    let artifacts = context["artifacts"].as_array().expect("artifact receipts");
    for (role, actual) in [
        ("openfx_worker", product_executable()),
        ("openfx_reference", binary.as_path()),
        ("openfx_test_executable", test_executable.as_path()),
    ] {
        let entries = artifacts.iter().filter(|entry| entry["role"] == role).collect::<Vec<_>>();
        assert_eq!(
            entries.len(),
            1,
            "artifact identity missing or ambiguous: {role}"
        );
        let recorded = Path::new(entries[0]["path"].as_str().expect("artifact path"));
        assert_eq!(
            std::fs::canonicalize(recorded).expect("recorded artifact"),
            std::fs::canonicalize(actual).expect("actual artifact"),
            "wrong artifact selected: {role}"
        );
        assert_eq!(
            hash(actual),
            entries[0]["sha256"],
            "artifact changed: {role}"
        );
    }
    let setup = Instant::now();
    let inspection = inspect_openfx_binary(product_executable(), &binary).expect("inspect Basic");
    let gain = constant_parameters([("scale".to_owned(), OpenFxParameterValue::Double(0.5))]);
    let pixels = usize::try_from(u64::from(width) * u64::from(height)).expect("pixel count");
    let mut input = mondrian_effects::EffectFloatFrame::from_pixels(
        mondrian_effects::EffectFrameExtent::new(width, height),
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_core::ImageSampling::UNIT_SQUARE,
        (0..pixels)
            .map(|index| {
                let x = (index % width as usize) as f32 / width as f32;
                let y = (index / width as usize) as f32 / height as f32;
                [-0.25 + x, 0.5 + y, 2.0 - x, 0.25 + y / 4.0]
            })
            .collect(),
    )
    .expect("owned Float fixture");
    let mut session = OpenFxFilterSession::prepare(
        product_executable(),
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        width,
        height,
        mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        mondrian_effects::EffectProjectGeometry::new(
            width,
            height,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
        &mut || Ok(()),
    )
    .expect("prepare real production resident worker");
    let pid = session.worker_process_id();
    let setup_ns = u64::try_from(setup.elapsed().as_nanos()).expect("setup duration");
    let mut timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: f64::from(rate_num) / f64::from(rate_den),
        first_frame: 0.0,
        last_frame: f64::from(count + warmup),
    };
    let mut durations = Vec::with_capacity(count as usize);
    let mut errors = Vec::new();
    for index in 0..(warmup + count) {
        timing.frame = f64::from(index);
        // Vary a deterministic source pixel so retained output cannot masquerade
        // as completed native work. Correctness is checked outside the timer.
        input.pixels_mut()[0][0] = -0.25 + index as f32 / 65536.0;
        let begin = Instant::now();
        let result = session.render(&timing, &gain, &input, &mut || Ok(()));
        let elapsed = u64::try_from(begin.elapsed().as_nanos()).expect("render duration");
        if index >= warmup {
            durations.push(elapsed);
        }
        match result {
            Ok(output) => {
                if session.worker_process_id() != pid {
                    errors.push("steady execution respawned a worker".into());
                    break;
                }
                let correct = output.pixels().len() == input.pixels().len()
                    && output.pixels().iter().zip(input.pixels()).all(|(actual, source)| {
                        (0..4).all(|channel| {
                            actual[channel].is_finite()
                                && (actual[channel] - source[channel] * 0.5).abs() < 1e-6
                        })
                    });
                if !correct {
                    errors.push(format!("independent gain oracle failed at frame {index}"));
                    break;
                }
            }
            Err(error) => {
                errors.push(error.to_string());
                break;
            }
        }
    }
    let shutdown = Instant::now();
    let shutdown_result = session.shutdown();
    let shutdown_ns = u64::try_from(shutdown.elapsed().as_nanos()).expect("shutdown duration");
    if let Err(error) = shutdown_result {
        errors.push(error.to_string());
    }
    let mut sorted = durations.clone();
    sorted.sort_unstable();
    let percentile = |percent: usize| -> Option<u64> {
        sorted.get((sorted.len() * percent).div_ceil(100).saturating_sub(1)).copied()
    };
    let missed_frames = durations.iter().filter(|&&nanos| nanos > frame_budget_ns).count();
    let missed_stage_budget = durations.iter().filter(|&&nanos| nanos > stage_budget_ns).count();
    let worker_hash = format!(
        "{:x}",
        sha2::Sha256::digest(
            std::fs::read(product_executable()).expect("actual product worker identity")
        )
    );
    let receipt = serde_json::json!({ "gate": "openfx_production_resident_cpu_frame_v1",
        "context": context, "context_sha256": hash(&machine_path),
        "fixture_sha256": inspection.binary_sha256(),
        "worker_sha256": worker_hash, "width": width, "height": height,
        "fps_num": rate_num, "fps_den": rate_den, "stage_budget_percent": stage_percent,
        "frame_budget_ns": frame_budget_ns, "stage_budget_ns": stage_budget_ns,
        "warmup_excluded": warmup, "samples_requested": count, "samples": durations.len(),
        "setup_ns": setup_ns, "shutdown_ns": shutdown_ns, "p50_ns": percentile(50),
        "p95_ns": percentile(95), "p99_ns": percentile(99), "max_ns": sorted.last(),
        "frame_budget_misses": missed_frames, "stage_budget_misses": missed_stage_budget,
        "render_ns": durations, "errors": errors,
        "oracle": "independent asymmetric HDR/negative/alpha gain on every output; timed render excludes oracle",
        "timed_boundary": "public OpenFxFilterSession::render including validation, hashes, copies, IPC, native work and output allocation" });
    let output_path = PathBuf::from(
        std::env::var_os("MONDRIAN_PERF_OUTPUT").expect("qualification JSON output path"),
    );
    std::fs::write(
        output_path,
        serde_json::to_vec_pretty(&receipt).expect("serialize receipt"),
    )
    .expect("write qualification receipt before budget verdict");
    assert!(errors.is_empty(), "native work failed: {errors:?}");
    assert_eq!(sorted.len(), count as usize);
    assert_eq!(
        missed_stage_budget, 0,
        "real resident frame exceeded declared NLE stage budget: {receipt}"
    );
}
