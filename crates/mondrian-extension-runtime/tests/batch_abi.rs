//! Independent API 1 vectors. No SDK, compiler or knowledge of worker framing.
//! The literals below describe the public guest ABI, not editor defaults.
use mondrian_extension_runtime::{
    batch::{Time, Timing},
    check_module, run, Failure, Interface, Layout,
};
use std::{path::Path, sync::atomic::AtomicBool};

const WORKER: &str = env!("CARGO_BIN_EXE_mondrian-extension-worker");

// Two functions with signatures () -> i32 and (i32,i32,i32) -> i32,
// and one page of exported memory. All section lengths fit a single byte.
fn module(buffer: &str, offset: &[u8], propose: &[u8]) -> Vec<u8> {
    let mut wasm = b"\0asm\x01\0\0\0".to_vec();
    wasm.extend([
        1, 12, 2, 0x60, 0, 1, 0x7f, 0x60, 3, 0x7f, 0x7f, 0x7f, 1, 0x7f,
    ]);
    wasm.extend([3, 3, 2, 0, 1, 5, 4, 1, 1, 1, 1]);
    let mut exports = vec![3];
    for (name, kind, index) in [("memory", 2, 0), (buffer, 0, 0), ("propose_v1", 0, 1)] {
        exports.push(name.len() as u8);
        exports.extend(name.as_bytes());
        exports.extend([kind, index]);
    }
    wasm.extend([7, exports.len() as u8]);
    wasm.extend(exports);
    let mut code = vec![2];
    for body in [offset, propose] {
        code.extend([body.len() as u8 + 2, 0]);
        code.extend(body);
        code.push(0x0b);
    }
    assert!(code.len() < 128);
    wasm.extend([10, code.len() as u8]);
    wasm.extend(code);
    // A malformed fixture must never count as a successful rejection.
    wasmi::Module::new(&wasmi::Engine::default(), &wasm[..]).unwrap();
    wasm
}

#[test]
fn batch_v1_checks_export_kind_status_and_full_buffer_bounds() {
    let worker = Path::new(WORKER);
    let cancel = AtomicBool::new(false);
    let check = |code: &[u8]| check_module(worker, code, Interface::BatchV1, &cancel);
    let invoke = |code: &[u8], writes| {
        run(
            worker,
            code,
            Layout::BatchV1 { reads: 2, writes },
            &[0., 0., 0.25, 0.75, 0., 0., 0., 0.],
            &[],
            &cancel,
        )
    };
    let ok = [0x41, 0];
    // i32.const 65504 leaves exactly 32 bytes. Admission must not call
    // buffer_v1 or propose_v1, even when execution would trap or reject.
    let exact = module("buffer_v1", &[0x41, 0xe0, 0xff, 3], &ok);
    check(&exact).unwrap();
    assert_eq!(
        invoke(&exact, 2).unwrap(),
        [0., 0., 0.25, 0.75, 0., 0., 0., 0.]
    );
    assert!(matches!(invoke(&exact, 16), Err(Failure::BadReply)));
    assert!(matches!(
        check_module(worker, &exact, Interface::TimedBatchV1, &cancel),
        Err(Failure::Rejected)
    ));
    for bad in [
        module("buffer_v1", &[0x41, 0xe1, 0xff, 3], &ok),
        module("buffer_v1", &[0x41, 0x7f], &ok),
        module("buffer_v1", &[0], &ok),
        module("buffer_v1", &ok, &[0x41, 1]),
    ] {
        check(&bad).unwrap();
        assert!(matches!(invoke(&bad, 2), Err(Failure::Rejected)));
    }
    let missing = module("other", &ok, &ok);
    assert!(matches!(check(&missing), Err(Failure::Rejected)));
    let mut wrong = exact.clone();
    let index = wrong.windows(10).position(|s| s == b"propose_v1").unwrap() + 11;
    wrong[index] = 0; // valid function, incorrect export signature
    wasmi::Module::new(&wasmi::Engine::default(), &wrong[..]).unwrap();
    assert!(matches!(check(&wrong), Err(Failure::Rejected)));
}

#[test]
fn timed_batch_v1_places_exact_pairs_after_the_actual_rows() {
    let worker = Path::new(WORKER);
    let cancel = AtomicBool::new(false);
    // From a nonzero buffer base, copy the two start numerators verbatim
    // to position lanes. f64 seconds would lose the low bit of each.
    let mut ops = Vec::new();
    for (source, destination) in [(64, 0), (112, 32)] {
        // i32.const 8, i32.const 8, i64.load offset=source, i64.store offset=destination
        ops.extend([0x41, 8, 0x41, 8, 0x29, 3, source, 0x37, 3, destination]);
    }
    ops.extend([0x41, 0]);
    let code = module("timed_buffer_v1", &[0x41, 8], &ops);
    check_module(worker, &code, Interface::TimedBatchV1, &cancel).unwrap();
    assert!(matches!(
        check_module(worker, &code, Interface::BatchV1, &cancel),
        Err(Failure::Rejected)
    ));
    let inputs = [(1_i64 << 53) + 1, (1_i64 << 53) + 3];
    let timing = inputs.map(|n| Timing {
        timeline_start: Time::new(n, 1),
        ..Timing::default()
    });
    let result = run(
        worker,
        &code,
        Layout::BatchV1 { reads: 32, writes: 1 },
        &[0.; 16],
        &timing,
        &cancel,
    )
    .unwrap();
    assert_eq!(result.len(), 16);
    for (row, n) in result.chunks_exact(8).zip(inputs) {
        assert_eq!(
            [row[0].to_bits(), row[1].to_bits()],
            [n as u32, (n >> 32) as u32]
        );
        assert!(row[2..].iter().all(|v| v.to_bits() == 0));
    }
}
