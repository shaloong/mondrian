# Testing

## Test Levels

- Unit tests: pure models, property mutations, widget state machines, route logic.
- Integration tests: app UI action flows, project lifecycle, export queue.
- Visual tests: widget geometry/paint command invariants.
- Golden image tests: renderer/compositor output where deterministic.
- Media compatibility tests: FFmpeg probe/decode fixtures.
- Color accuracy tests: color transform plans and known sample conversions.
- Performance smoke tests: lifecycle/render/export paths.

## UI Tests

For widgets:

- pointer and keyboard focus separately
- disabled/hidden state cleanup
- layout under small/large bounds
- overlay hit/paint order
- tokenized visual metrics
- accessibility role/name/state/value

For event routing:

- focus traversal
- shortcut scope priority
- unmatched shortcut fallthrough
- pointer capture release
- stale widget cleanup
- IME ownership

## Commands

```bash
python scripts/cargo_test.py --workspace
python scripts/cargo_test.py -p mondrian-ui-widgets
python scripts/cargo_test.py -p mondrian-ui-events
python scripts/cargo_test.py -p mondrian-app app_ui
```

App extension tests launch the real extension worker. Native imports also
launch the product executable as an isolated media probe. Before running
these tests, build both executables from the same revision, with the same
target directory and profile as the test harness.

```bash
cargo build --locked --profile test -p mondrian-extension-runtime
cargo build --locked --profile test -p mondrian-app --bin mondrian
```

Repeat these builds after switching branches or changing the media probe
payload. A library-only test build can leave a stale sibling executable
that returns incomplete metadata, even when the file picker succeeds.

Use the Python entry point (python3 on Unix) for local and CI regression runs.
It forwards Cargo test arguments and gives the child processes a private
temporary directory. Normal exits and test failures reclaim the entire run
after Cargo returns, including project fixtures shared with background workers.
Keep reports you need outside that directory. Direct cargo test, a killed
launcher and explicit external paths do not have this cleanup guarantee.
Run python scripts/test_scratch.py to check isolation and exit propagation.

On Linux the launcher also applies the [graphics loader policy](../architecture/linux-graphics-process.md)
to test children. It leaves the parent environment unchanged and reports a
conflicting setting before launching Cargo. When invoking Cargo or a libtest
binary directly on Linux, set `VK_LOADER_DISABLE_DYNAMIC_LIBRARY_UNLOADING=1`
before starting the process. Parallel GPU tests can otherwise crash in driver
discovery while another graphics owner is being destroyed.

Renderer effect parity tests require an integrated or discrete adapter by
default. For a software correctness run, set `MONDRIAN_EFFECT_TEST_ADAPTER`
to `llvmpipe` with Mesa Vulkan or `warp` with Microsoft DX12. This selects
the expected adapter identity for the tests, not the wgpu device. A mismatch
fails the run. The same kernels, readbacks and pixel budgets apply. Hosted
software runs provide no physical GPU or realtime qualification. Leave the
variable unset or use `hardware` when validating on a physical GPU.

Windows CI uses DX12 for native preflight and App tests. For the workspace
suite on GPU-less Windows runners, `scripts/install-windows-lavapipe.ps1`
extracts hash-pinned [Mesa](https://github.com/pal1000/mesa-dist-win/releases/tag/26.3.3)
and [LunarG Vulkan Runtime](https://vulkan.lunarg.com/sdk/home#windows)
components. The [Windows loader](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderDriverInterface.md)
ignores driver override variables in elevated processes. Only on disposable
GitHub runners, the workspace step registers its own manifest in a fresh
Program Files directory and removes that registration in `finally`. No
driver ships with Mondrian. The test job reserves 16 MiB of native thread stack at link time
for large shaders. `RUST_MIN_STACK` alone affects only Rust-created threads.
Both CI software drivers use `GALLIVM_PERF=nopt` to reduce JIT work on
cold caches. Use the same setting for local reproduction. Keep the device
deadlines and readback assertions unchanged.

### Windows native Worker qualification

In an ordinary Medium-integrity developer shell with a trusted checkout,
activate the [Windows development environment](windows-development.md)
before running the qualification.

```powershell
. ./scripts/enter-windows-development.ps1
python -B scripts/test_windows_native_workers.py
```

The runner builds the test-profile Worker and App in the same Cargo tree,
checks the exact three ignored tests for script execution, error retirement
and temporary editor previews, then runs them serially in a private scratch
directory. It respects `CARGO_TARGET_DIR` and defaults to
`%LOCALAPPDATA%\Mondrian\target-windows`. If an inherited target is Low,
pass `--target-dir` with a separate, trusted local build directory.

Windows uses the [lower of the caller and executable integrity levels](https://learn.microsoft.com/en-us/windows/win32/secauthz/mandatory-integrity-control).
Starting a Low test executable from a normal terminal can still prevent
AppContainer profile creation. Build the host in its own directory. Keep
the source sandbox, existing artifacts and Worker confinement intact.
The default instance-retirement tests do not exercise a real launch.

Ignored performance smoke tests write JSONL output when their env vars are set.

Run `python3 scripts/arch_metrics.py --json` from a Git checkout to inspect
direct and indirect normal workspace dependencies. The check combines all
declared targets and optional features, excludes build and dev edges, and
prints a shortest path for each forbidden pair. This describes the workspace
architecture across configurations. A forbidden dependency returns a nonzero
status. Run `python -B scripts/test_arch_metrics.py` to verify the checker.
Renderer preparation may read an immutable Timeline
revision. Review the boundary with frame evaluation separately. File sizes,
literal shader includes and Rust text matches include tests and only guide
inspection. They cannot measure test coverage or prove a shader is unused.

## Frozen plugin host lab

`scripts/validation/invoke-plugin-host-lab.ps1` executes explicit frozen libtest
groups on Windows using `mondrian_plugin_lab_runner`, built from
`mondrian-validation-launcher`. It reuses that crate's suspended-spawn,
Job assignment/resume, kill-on-close and active-process accounting. A successful
parent exit with a live descendant fails the gate; the owner terminates and
settles the tree. The original process deadline and a separate two-second cleanup
budget are recorded. Output goes to create-only files without pipe draining.
This is test supervision, not preloader attestation or a native security sandbox.

A schema-1 manifest names `sourceRoot`, `sources` (`path`/`sha256`), `artifacts`
(`id`/absolute `path`/`sha256`), a `runner` artifact ID, and `groups`
(`id`/`artifact`/literal `arguments`/`expectedPassed`/`timeoutSeconds`). Optional
`environment` binds helper/fixture paths and runtime search paths. The producer
must select matching source and binaries; the runner does not prove that a
producer's source list is complete. Include the full relevant dependency closure,
every helper/plugin artifact and independent source/build receipts.

The controller retains artifact read leases, freezes manifest bytes, checks source
hashes before and after execution, and requires one exact passing libtest summary
with zero failures/ignored tests plus a successful native-owner report. Existing
evidence directories and duplicate group IDs are refused. Failed, timed-out or
unproved settlement cannot qualify a group. Receipts keep full-standard and
full-performance qualification false; group elapsed time is not a plugin benchmark.
See [native qualification](native-plugin-compatibility.md) for executed
controls and the [sprint index](plugin-host-sprint.md) for the capability matrices.

If the native runner itself hangs, the PowerShell controller preserves the
original failure and uses one two-second observation budget after requesting
runner termination. Cleanup is idempotent and has no unconditional exit wait.
An observed runner exit still requires the native owner's receipt to prove
descendant settlement; missing settlement evidence always fails. The observation
budget does not guarantee a hard bound on the operating system's kill call.

## Reference media and projects

Reference media, Golden/Stress Project contracts, validation tiers, and Windows
machine evidence are specified in [Reference Validation](reference-validation.md).
The PR manifest gate is:

```powershell
pwsh -File scripts/validation/validate-reference-assets.ps1 -Tier Pr
```

Unit or simulated performance tests cannot substitute for a required real-media
nightly or release result.
