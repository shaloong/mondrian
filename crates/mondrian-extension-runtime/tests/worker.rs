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
        program(&[4, 4, 1, 0x70, 0, 1], &id), // table
        b"\0asm\x01\0\0\0\x02\x08\x01\x01x\x01y\x03\x7f\0".to_vec(), // imported global
        b"\0asm".to_vec(),
    ] {
        assert!(matches!(run(&code), Err(Failure::Rejected)));
    }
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
