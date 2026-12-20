"""Fixed Wasm checks. Only the reference engine mode requires wasmtime==51.0.0."""
import json
import subprocess
import sys
from time import perf_counter


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def propose(engine, wasm, instantiate):
    # This fixed guest gets three scalars. No host handle or general IPC import.
    payload = sys.stdin.buffer.read(4097)
    require(len(payload) <= 4096, "selection exceeds budget")
    selection = json.loads(payload)
    require(set(selection) == {"api", "values"} and selection["api"] == 1, "bad snapshot")
    scale, opacity = selection["values"]
    require(set(scale) == {"scale"} and set(opacity) == {"opacity"}, "wrong read scope")
    x, y = scale["scale"]
    module = wasm.Module(engine, """
        (module
          (func (export "inset") (param f32 f32 f32) (result f32 f32 f32)
            local.get 0 f32.const 0.5 f32.mul
            local.get 1 f32.const 0.5 f32.mul
            local.get 2 f32.const 0.8 f32.mul))
    """)
    store, exports = instantiate(module)
    x, y, alpha = exports["inset"](store, x, y, opacity["opacity"])
    print(json.dumps({"api": 1, "writes": [{"scale": [x, y]}, {"opacity": alpha}]},
                     allow_nan=False))


def run(author):
    import wasmtime as wasm
    from importlib.metadata import version

    config = wasm.Config()
    if sys.platform == "darwin":
        config.target = "pulley64"
    config.consume_fuel = True
    engine = wasm.Engine(config)

    def instantiate(module):
        store = wasm.Store(engine)
        store.set_limits(memory_size=65536, memories=1, instances=1, tables=0)
        store.set_fuel(10000)
        return store, wasm.Instance(store, module, []).exports(store)

    if author:
        return propose(engine, wasm, instantiate)

    start = perf_counter()
    module = wasm.Module(engine, """
        (module (memory 1)
          (func (export "choose") (param i32) (result i32)
            local.get 0 i32.const 1 i32.eq)
          (func (export "grow") (result i32) i32.const 1 memory.grow)
          (func (export "spin") (loop br 0))
          (func (export "touch") (result i32)
            i32.const 0 i32.load8_u
            i32.const 0 i32.const 1 i32.store8))
    """)
    store, exports = instantiate(module)
    cold = perf_counter() - start
    require(exports["choose"](store, 1) == 1 and exports["choose"](store, 2) == 0,
            "unexpected selection predicate")
    require(exports["grow"](store) == -1, "memory limit not enforced")
    require([exports["touch"](store) for _ in range(2)] == [0, 1], "invalid memory fixture")
    try:
        exports["spin"](store)
    except wasm.Trap as trap:
        require(trap.trap_code == wasm.TrapCode.OUT_OF_FUEL, "wrong trap")
    else:
        raise RuntimeError("unbounded execution")
    other, fresh = instantiate(module)
    require(fresh["touch"](other) == 0, "instance state leaked")
    for namespace, function in [("wasi_snapshot_preview1", "path_open"),
                                ("mondrian", "dispatch")]:
        requested = wasm.Module(engine, f'(module (import "{namespace}" "{function}" (func)))')
        try:
            instantiate(requested)
        except wasm.WasmtimeError:
            continue
        raise RuntimeError("unexpected host import")
    print(json.dumps(dict(wasmtime=version("wasmtime"), checks="pass",
                          compile_and_instantiate_ms=round(cold * 1000, 2))))


def measure_worker(binary):
    """Time fresh processes including pipes and verify every reply before reporting."""
    from pathlib import Path
    from statistics import median
    from struct import pack

    worker = Path(binary).resolve(strict=True)
    example = Path(__file__).resolve().parents[1] / "docs/extensions/examples/wasm-scale.json"
    transform = json.loads(example.read_text(encoding="utf-8"))["commands"][0]["steps"][0]["wasm"]
    require(transform["fields"] == ["scale"], "unexpected example shape")
    for rows in (2, 32):
        values = range(1, 2 * rows + 1)
        fmt = f"<{len(values)}f"
        frame = (b"MXW4" + bytes([0, rows, 2, 0]) + pack(fmt, *values)
                 + bytes(transform["module"]))
        expected = pack(fmt, *(n / 2 for n in values))
        timings = []
        for _ in range(21):
            start = perf_counter()
            reply = subprocess.run([worker], input=frame, capture_output=True, timeout=10,
                                   env={}, check=True)
            timings.append((perf_counter() - start) * 1000)
            require(reply.stdout == b"MXW4" + expected, "unexpected transform result")
        print(json.dumps(dict(rows=rows, processes=len(timings),
                              median_ms=round(median(timings), 2),
                              p95_ms=round(sorted(timings)[-2], 2))))


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--worker":
        measure_worker(sys.argv[2])
    elif sys.argv[1:] in (["--fixture"], ["--fixture", "--author"]):
        run("--author" in sys.argv)
    else:
        require(sys.argv[1:] in ([], ["--author"]), "unexpected arguments")
        subprocess.run([sys.executable, "-B", __file__, "--fixture", *sys.argv[1:]],
                       timeout=15, check=True)
