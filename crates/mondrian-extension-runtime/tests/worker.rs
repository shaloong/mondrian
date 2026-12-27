use mondrian_extension_runtime::{evaluate, Failure, MAX_MODULE};
use std::{path::Path, sync::atomic::AtomicBool};

const WORKER: &str = env!("CARGO_BIN_EXE_mondrian-extension-worker");

// Minimal WebAssembly binary with transform(i32,f32)->f32. Keep WAT and
// compilation toolchains out of the worker and of normal package loading.
fn program(extra: &[u8], ops: &[u8]) -> Vec<u8> {
    let mut module = b"\0asm\x01\0\0\0\x01\x07\x01\x60\x02\x7f\x7d\x01\x7d\x03\x02\x01\0".to_vec();
    module.extend(extra);
    module.extend(b"\x07\x0d\x01\x09transform\0\0");
    let n = ops.len() as u8;
    module.extend([10, n + 4, 1, n + 2, 0]);
    module.extend(ops);
    module.push(11);
    module
}

#[test]
fn worker_is_bounded_and_reusable_after_bad_guests() {
    let run = |code: &[u8]| {
        evaluate(
            Path::new(WORKER),
            code,
            2,
            &[1., 2., 3., 4.],
            &AtomicBool::new(false),
        )
    };
    let id = [0x20, 1];
    for code in [
        program(&[], &[3, 64, 12, 0, 11, 0]), // infinite loop, then unreachable
        program(&[], &[0x43, 0, 0, 0xc0, 0x7f]), // NaN
        program(&[5, 3, 1, 0, 2], &id),       // two memory pages
        program(&[4, 4, 1, 0x70, 0, 1], &id), // unbounded table
        program(&[4, 6, 1, 0x70, 1, 1, 0x81, 2], &id), // maximum 257
        program(&[4, 9, 2, 0x70, 1, 1, 1, 0x70, 1, 1, 1], &id), // two tables
        b"\0asm\x01\0\0\0\x02\x08\x01\x01x\x01y\x03\x7f\0".to_vec(), // imported global
        b"\0asm".to_vec(),
    ] {
        assert!(matches!(run(&code), Err(Failure::Rejected)));
    }
    let bounded = program(&[4, 5, 1, 0x70, 1, 1, 1], &id);
    assert_eq!(run(&bounded).unwrap(), [1., 2., 3., 4.]);
    let mut too_big = program(&[], &id);
    too_big.resize(MAX_MODULE + 1, 0);
    assert!(matches!(run(&too_big), Err(Failure::InvalidInput)));
    let code = program(&[], &[0x20, 1, 0x20, 0, 0xb2, 0x92]); // add component index
    assert_eq!(run(&code).unwrap(), [1., 3., 3., 5.]);
    assert!(matches!(
        evaluate(Path::new(WORKER), &code, 1, &[1.], &AtomicBool::new(true)),
        Err(Failure::Cancelled)
    ));
}

#[test]
fn worker_reports_transform_protocol_only_for_the_packaging_command() {
    let run = |args: &[&str]| std::process::Command::new(WORKER).args(args).output().unwrap();
    let output = run(&["--verify-runtime", "--worker"]);
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        format!(
            "mondrian-extension-worker/{}",
            mondrian_extension_runtime::PROTOCOL_VERSION
        )
        .as_bytes()
    );
    for args in [
        &["--verify-runtime"][..],
        &["--verify-runtime", "--worker", "extra"],
    ] {
        assert!(!run(args).status.success());
    }
}

#[test]
fn worker_checks_admission_without_executing_the_guest() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let check = |code: &[u8]| {
        let mut child = Command::new(WORKER)
            .arg("--check-module")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(code).unwrap();
        let result = child.wait_with_output().unwrap();
        assert_eq!(result.stdout, mondrian_extension_runtime::MAGIC.as_slice());
        result.status.success()
    };
    // An unreachable body is valid but would trap if called.
    assert!(check(&program(&[], &[0])));
    assert!(!check(&program(&[4, 4, 1, 0x70, 0, 1], &[0])));
    assert!(!check(b"\0asm\x01\0\0\0")); // no transform export
    assert!(!check(b"\0asm\x01\0\0\0\x02\x08\x01\x01x\x01y\x03\x7f\0"));
}

#[test]
fn worker_is_bounded_by_batch_layout_and_declared_fields() {
    use mondrian_extension_runtime::{batch, run, Layout};
    let layout = Layout::BatchV1 { reads: batch::SCALE, writes: batch::OPACITY };
    for bad in [
        [0, 1, 1, 1],
        [1, 0, 1, 1],
        [1, 1, 0, 1],
        [1, 1, 1, 0],
        [1, 1, 1, 128],
        [2, 1, 1, 1],
    ] {
        assert!(Layout::parse(bad).is_none());
    }
    assert!(layout.count(batch::MAX_ROWS as u8 + 1).is_none());
    let scalar = program(&[], &[0x20, 1]);
    let invoke = |values: &[f32]| {
        run(
            Path::new(WORKER),
            &scalar,
            layout,
            values,
            &[],
            &AtomicBool::new(false),
        )
    };
    let mut row = batch::Clip { scale: Some([0.5, 1.]), ..Default::default() }.pack();
    assert!(matches!(invoke(&row), Err(Failure::Rejected)));
    assert!(matches!(invoke(&row[1..]), Err(Failure::InvalidInput)));
    row[0] = 1.;
    assert!(matches!(invoke(&row), Err(Failure::InvalidInput)));
}

#[test]
fn worker_admission_uses_the_requested_interface_and_never_runs_exports() {
    use mondrian_extension_runtime::{check_module, Interface};
    let worker = Path::new(WORKER);
    let stop = AtomicBool::new(false);
    let trap = program(&[], &[0]);
    check_module(worker, &trap, Interface::Scalar, &stop).unwrap();
    assert!(matches!(
        check_module(worker, &trap, Interface::BatchV1, &stop),
        Err(Failure::Rejected)
    ));
    assert!(matches!(
        check_module(worker, &trap, Interface::Scalar, &AtomicBool::new(true)),
        Err(Failure::Cancelled)
    ));
    for import in [
        "fd_read",
        "path_open",
        "sock_open",
        "proc_spawn",
        "clipboard_copy",
    ] {
        // (import "host" "<name>" (func (type 0))) before the transform.
        let mut module = program(&[], &[0x20, 1]);
        let mut section = vec![2, 9 + import.len() as u8, 1, 4];
        section.extend_from_slice(b"host");
        section.push(import.len() as u8);
        section.extend_from_slice(import.as_bytes());
        section.extend([0, 0]);
        let export = module.windows(9).position(|s| s == b"transform").unwrap();
        module[export + 10] = 1;
        module.splice(17..17, section);
        assert!(
            matches!(
                check_module(worker, &module, Interface::Scalar, &stop),
                Err(Failure::Rejected)
            ),
            "{import}"
        );
        assert!(matches!(
            evaluate(worker, &module, 1, &[1.], &stop),
            Err(Failure::Rejected)
        ));
    }
    check_module(worker, &trap, Interface::Scalar, &stop).unwrap();
}

#[test]
fn unused_ambient_imports_are_rejected_before_admission_and_execution() {
    use mondrian_extension_runtime::{check_module, Interface};
    let stop = AtomicBool::new(false);
    let worker = Path::new(WORKER);
    let check = |code: &[u8]| check_module(worker, code, Interface::Scalar, &stop);
    let run = |code: &[u8]| evaluate(worker, code, 1, &[3.], &stop);

    let identity = program(&[], &[0x20, 1]);
    check(&identity).unwrap();
    assert_eq!(run(&identity).unwrap(), [3.]);
    for (namespace, name) in [
        ("wasi_snapshot_preview1", "path_open"),
        ("wasi_snapshot_preview1", "sock_accept"),
        ("host", "launch"),
        ("other_extension", "read"),
    ] {
        // Add an unused function of type 0 and shift the exported function
        // index. Validate independently so malformed fixtures cannot pass.
        let mut import = vec![1, namespace.len() as u8];
        import.extend(namespace.as_bytes());
        import.push(name.len() as u8);
        import.extend(name.as_bytes());
        import.extend([0, 0]);
        let mut code = identity.clone();
        let export = code.windows(9).position(|s| s == b"transform").unwrap();
        code[export + 10] = 1;
        let after_type = 10 + usize::from(code[9]);
        code.splice(
            after_type..after_type,
            [2, import.len() as u8].into_iter().chain(import),
        );
        let engine = wasmi::Engine::default();
        let module = wasmi::Module::new(&engine, &code[..]).unwrap();
        assert_eq!(module.imports().len(), 1);
        assert!(matches!(check(&code), Err(Failure::Rejected)));
        assert!(matches!(run(&code), Err(Failure::Rejected)));
    }
}

#[test]
fn worker_requires_explicit_time_fields_and_a_timed_buffer() {
    use mondrian_extension_runtime::{
        batch::{self, Time, Timing},
        run, Layout,
    };
    let layout = Layout::BatchV1 { reads: batch::START, writes: batch::SCALE };
    let stop = AtomicBool::new(false);
    let module = program(&[], &[0x20, 1]);
    let invoke = |times: &[Timing]| {
        run(
            Path::new(WORKER),
            &module,
            layout,
            &[0.; batch::WIDTH],
            times,
            &stop,
        )
    };
    let valid = Timing {
        timeline_start: Time::new(-1, 48_000),
        ..Default::default()
    };
    let extra = Timing { duration: Time::new(1, 1), ..valid };
    assert_eq!(Timing::checked(valid.pack(), batch::START), Some(valid));
    assert_eq!(Timing::checked(extra.pack(), batch::START), None);
    assert_eq!(Timing::checked([0, 1, 0, 0, 0, -1], batch::START), None);
    for bad in [&[][..], &[valid, valid], &[extra], &[Timing::default()]] {
        assert!(matches!(invoke(bad), Err(Failure::InvalidInput)));
    }
    assert!(matches!(invoke(&[valid]), Err(Failure::Rejected)));
    assert!(Layout::parse([1, 1, batch::SCALE, batch::START]).is_none());
}
