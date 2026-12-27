# Official OpenFX Basic Gain qualification fixture

The explicit `DissolveReference` target additionally checks an externally
supplied, unmodified `net.sf.openfx.DissolvePlugin`1.0 through the named Transition
C ABI. It checks complete Float32 straight RGBA, negative/HDR values, input-name
ordering, forward/backward time, repeated sessions and stop/recovery.
Build with `cmake --build /path/to/build --config Release --target DissolveReference`,
then pass the native plugin binary and its `.ofx.bundle` directory as the two
arguments (`Release/DissolveReference.exe` with MSVC; `DissolveReference` with a
single-config generator). Supply the original external binary and bundle
locally. Verify the actual transition progress, named inputs and output
pixels under the same project and playback settings.

This project builds the official Basic Gain example from OpenFX commit
`e40728885390ec16276d11e00025de9b4282060c` as an external `.ofx.bundle`.
The checkout and built binary stay outside the product and Git tree. The
example's upstream BSD-3-Clause license and source remain with its checkout.
The fixture has no Conan dependency; it compiles only `Examples/Basic/basic.cpp`
and uses the official headers and `Info.plist`.

```sh
git clone https://github.com/AcademySoftwareFoundation/openfx.git /path/to/openfx
git -C /path/to/openfx checkout e40728885390ec16276d11e00025de9b4282060c
cmake -S tests/openfx_reference -B /path/to/build \
  -DOPENFX_SOURCE_DIR=/path/to/openfx
cmake --build /path/to/build --config Release
```

On Windows, point `MONDRIAN_OPENFX_REFERENCE_BINARY` to
`/path/to/build/Basic.ofx.bundle/Contents/Win64/Basic.ofx`; on macOS use
`Contents/MacOS/Basic.ofx`; on Linux use
`Contents/Linux-x86-64/Basic.ofx`. Then run:

```sh
cargo test -p mondrian-app --test openfx_host \
  official_basic_filter_renders_authored_float32_pixels_in_child -- --ignored --nocapture
```

The test verifies pinned discovery, parameter description, native Float32
rendering, authored per-component gains on a later frame with a non-square
pixel aspect ratio, preservation of negative/HDR/alpha values, and equality
between direct host and compiled effect-graph output.
The result qualifies this example and this host subset only; other vendors,
contexts, pixel formats, and controls require separate evidence.

Build `TemporalThirdParty` in Release and pass the published OpenFX-Misc
binary and bundle to exercise temporal sampling (TimeBlur 1.0). An optional worker count accepts
1–4. Append `--hd` after the count for the same seven checks at 1280×720
and per-case native render times. These timings use resident Float32 images
and exclude media decoding, IPC and presentation.

The Native Host CI matrix builds the ImageMemoryOwnership fixture with the
tracked host and the official Basic binary. Run the same check locally after
configuring the build above.

```sh
cmake --build /path/to/build --config Release --target ImageMemoryOwnership
ctest --test-dir /path/to/build -C Release --output-on-failure -R '^OpenFxImageMemoryOwnership$'
```

The fixture covers allocation refusal and recovery, Source and Output
image-handle ownership, descriptor boundaries, concurrent image memory pins
and general suite allocation through teardown.

Property read bounds use the actual tracked Property Suite in a small native
target, covering four scalar types with raw fixed/variable/empty, hooked and
chained storage. Invalid indices/counts must return BadIndex without writing;
valid prefixes retain the untouched suffix. Run `cmake --build /path/to/build
--config Release --target PropertyReadBounds`, then
`/path/to/build/Release/PropertyReadBounds.exe` on Windows multi-config builds
(use the generator's executable path elsewhere). Success is zero failures and
exit0. CatalogProbe additionally checks real Image/Clip/Effect/action properties
in the existing four-version Catalog-to-Graph pixel gate. These owned controls
do not establish full Property V1, whole-host memory or platform compatibility.

Build and run `InteractLifetime` the same way. It checks the native Create/
Destroy transition, view geometry on the retained handle, and untouched
destinations for empty, partial and unavailable property reads.

The `ViewerOverlay` target also builds `ViewerOverlayProbe.ofx.bundle`. Set
`MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG` to a fresh file path and run `ViewerOverlay`
with the fixture binary and bundle paths. The native test covers the six Draw
Suite primitives, UTF-8, stale contexts, budget refusal and the retained effect
owner across view changes and close.

For the Worker gate, also set `MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY` to that
binary and `MONDRIAN_OPENFX_PRODUCT_BINARY` to the built `mondrian` executable.
With a fresh action log, run
`cargo test -p mondrian-app --lib viewer_overlay_follows_published_pixels_on_the_original_worker -- --ignored`.
The gate checks pixels, geometry, commands, stale-frame rejection and process
teardown through the actual app Worker. It also checks action-scoped notices,
including refused Draw, and persistent warning state across Render and Close.

Build `--config Release --target FramePixels` and run `Release/FramePixels.exe`
(adjust for the generator). It checks Float32 RGBA classification and unchanged
input bits across exponent classes, signs, NaN payload boundaries and mixed
lanes. It checks every binary16 representation in packed and trailing lanes at
an unaligned address, and compares the Float32 viewport result bit for bit with
the mathematical value of every finite binary16 encoding. The product gates
exercise rendering, publication and worker shutdown.

Native reuse is qualified separately in a supervised test child:

```sh
cargo test -p mondrian-app --all-features --lib \
  official_basic_native_session_reuses_authored_frames_in_supervised_child \
  -- --ignored --nocapture
```

This checks repeated native session creation/destruction, same-frame parameter
edits, seeks, changing input/PAR, omitted-control defaults and poisoned-handle
retirement. It does not replace the product worker or cross-vendor matrix.

The build also creates a separate `SessionProbe.ofx.bundle`. Its small owned
wrapper includes the untouched official example from the external checkout;
upstream notices and license remain attached. This fixture checks render-action
flags and change-action grouping, advertises required/optional sequential or
temporal contracts, and can deliberately return success without producing a
new output. Neither fixture is packaged with Mondrian.

Set `MONDRIAN_OPENFX_SESSION_PROBE_BINARY` to its platform binary and run:

```sh
cargo test -p mondrian-app --all-features --lib \
  native_session_enforces_independent_frame_and_action_contracts \
  -- --ignored --nocapture
```

Seven supervised scenarios qualify normal and optional sequential execution,
required sequential and temporal rejection, instance-level admission changes,
runtime contract changes, and stale-output rejection. The probe independently
rejects any begin/render/end action falsely claiming sequential execution or
any parameter-change action outside a nonempty begin/end group.

Resident process/mapping reuse is checked by the `official_basic_resident_sessions_reuse_workers_and_isolate_frames`
integration test. Preview/Export test consumers keep different stable child
identities across edits/seeks and changing inputs; cancellation of one consumer
cannot retire the other. A separate native hang scenario uses the probe bundle:

```sh
# Set MONDRIAN_OPENFX_SESSION_PROBE_MODE=hang in the test command environment.
cargo test -p mondrian-app --all-features --test openfx_host \
  resident_worker_cancellation_retires_and_reaps_a_hung_native_render \
  -- --ignored --nocapture
```

The latter interrupts a five-second native render and confirms the retired
session cannot be reused. It qualifies supervised cancellation for the session
API. Authored Effect cancellation and the controlled host-frame charge now
use the same execution-owned factory seam; physical native heaps and persistent
production residency remain separate qualification.

The normal and optional SessionProbe scenarios additionally hold two Source
image handles, release the first, then read and release the second before the
official Basic implementation fetches Source again. This checks action-scoped
input ownership and prevents image release from freeing session pixel storage.

Authored native factory qualifications (run separately because probe mode is
chosen by the test command environment):

```sh
# MONDRIAN_OPENFX_SESSION_PROBE_MODE=unfetched
cargo test -p mondrian-app --all-features --test openfx_host \
  authored_native_factory_reuses_instances_and_rejects_stale_output \
  -- --ignored --nocapture

# MONDRIAN_OPENFX_SESSION_PROBE_MODE=hang
cargo test -p mondrian-app --all-features --test openfx_host \
  authored_native_factory_observes_mixed_execution_deadline \
  -- --ignored --nocapture
```

The reuse test also denies a one-byte-short frame grant before worker creation,
then retries successfully without quarantining the definition. A new generation
must get a fresh native instance after stale-output failure. The deadline test
executes the authored Filter through the prepared CPU-prefix route, rather than
calling the host session directly. Neither qualification requires a GPU device.
When running all ignored integration tests in `hang` mode, skip the
`authored_native_factory_reuses_instances_and_rejects_stale_output` test and
run it separately in `unfetched` mode.

The ordinary Float32 Session and Timeline compositor also carry the same owner:

```sh
# MONDRIAN_OPENFX_SESSION_PROBE_MODE=hang
cargo test -p mondrian-app --all-features --test openfx_host \
  authored_native_factory_observes_scalar_and_timeline_owner_stops \
  -- --ignored --nocapture
```

This interrupts the five-second native action through the scalar Session with
an owner deadline, then through the Timeline compositor with the owner token.
Both produce an exact stopped result without quarantining the definition.

The lifetime probe now requires independent overlapping Source and Output image
handles, releases one and reads the other, then lets Basic fetch again. Native
handles borrow the action's read-only Source/writable Output mappings. No image
wrapper or native frame allocation is retained between actions. Output clears
on its first fetch; an unfetched frame cannot publish an old raster. Factory
admission now counts three host rasters, plus executor staging; the one-pixel
pixel component is 80 bytes, with 48 bytes of host rasters. The complete owned
callback stack/guard and fixed thread/mutex state are additionally charged by
the native sizing getter; boundary tests use that total, not a pixel-only grant.

The same probe forbids Source fetches in Create/Destroy, BeginInstanceChanged
and Begin/EndSequenceRender, and exercises legal user-edited InstanceChanged
Source fetches. These checks cover actual action availability rather than only
pointer refresh. The `leak_source` fault probe deliberately leaves one Source
handle unreleased at Render return: the host rejects output and poisons the
session so a second render cannot run. The authored UHD test uses the official Basic bundle:

```sh
cargo test -p mondrian-app --all-features --test openfx_host \
  authored_uhd_filter_fits_professional_working_grant -- --ignored --nocapture
```

It rejects a one-byte-short total grant: 663,552,000 pixel bytes plus the declared
controlled native owner reservation. It then renders the
complete unclamped frame under 768 MiB, including distinct corner samples.

The same UHD case preserves the nominal eight-instance/384 MiB optional
retention limit. The complete native owner exceeds that limit: active execution
under 768 MiB succeeds, but the worker is not retained. Reversed-source seeks
remain correct through fresh stateless preparation. Its cold preparation cost
has not passed realtime performance qualification; the product UHD retention
policy must be assessed separately. The low-resolution unfetched-output probe
still fits its retention grant and proves actual worker reuse across frames. The one-pixel unfetched probe also changes frame generation before
its required second-call failure, detecting accidental worker restarts.

Choice qualification uses MONDRIAN_OPENFX_SESSION_PROBE_MODE=choice and the ignored integration test choice_filter_preserves_canonical_indices_and_native_pixels. The owned wrapper declares duplicate captions with extreme signed ChoiceOrder ranks; its native Render reads the authored original index through paramGetValueAtTime, as required in Render actions. The test compares per-index Float32 output against expected gains and exercises the same choice through the compiled effect graph. This qualification does not establish StrChoice or historical-time access.

The Choice scenario also checks invalid plugin writes in InstanceChanged,
where current-value access is legal, and verifies preservation of the current
index. A resident worker processes default/0/2/1/default edits without changing
process identity. Full parameter-suite semantics beyond this scenario require
separate qualification.

## String-valued choices

Set `MONDRIAN_OPENFX_SESSION_PROBE_MODE` to `strchoice` or `strchoice_default`
and run the ignored `string_choice_filter_preserves_keys_and_native_pixels`
integration test. The wrapper declares stable enum strings independently of
captions/ranks. Tests compare direct and compiled-graph Float32 pixels and
reuse one worker across edits/default restoration. Invalid plugin writes in
InstanceChanged must retain the current string value. The second mode omits
the default and requires the SDK-defined first enum.

For `strchoice_duplicate`, `strchoice_gap`, `strchoice_missing_enum` and
`strchoice_bad_default`, run the ignored
`malformed_string_choice_is_rejected_before_registration` integration test.
Each scenario must reject both description and effect registration before
any processor instance is authored. These fixtures do not establish historical
time access, dynamic option rebinding or the broader vendor matrix.

The Choice/StrChoice scenarios also declare static Double, Boolean and Integer
controls. They compare current values against past/future fractional-time queries
for all five scalar kinds and require NaN/infinity to return ErrValue without
publishing output values. This qualifies constant non-animatable snapshots;
potentially animated parameters still require separate complete temporal binding.

Static Double calculus is also checked through the actual parameter varargs
suite: zero derivatives; forward, reversed and equal endpoints; finite
endpoints with overflowing differences; zero/subnormal/signed/extreme values;
NaN/infinity admission and preservation of outputs on failure. The Rust matrix
reuses one resident worker and compares pixels, then exercises the compiled
graph. Animatable Double calculus must return MissingHostFeature until a
complete Core-backed temporal binding is implemented.


## String values

Set `MONDRIAN_OPENFX_SESSION_PROBE_MODE=strings` and run the ignored
`string_filter_description_preserves_all_native_modes` integration test. The owned
wrapper declares eight String controls: all six SDK modes, with both existing/new
policies for file and directory paths. Native Render reads exact UTF-8 bytes through
`paramGetValueAtTime` and derives a gain from their lengths, so the oracle compares
actual Float32 output against the authored snapshot rather than a transport echo.

The same worker processes defaults, Unicode/multiline/empty edits, a 64 KiB value,
and default restoration. The plugin probes finite past/future static reads, rejected
nonfinite times, null/oversized setters and preservation of caller output/value.
Rejected host snapshots must leave the worker reusable. Native metadata support
is separate from product editing: Label/RTF controls currently reject effect
registration until their faithful authoring contracts are implemented.


`strings_text` with `string_text_modes_execute_through_authored_compiled_graph`
qualifies SingleLine/MultiLine presentation metadata and authored empty/multiline
values through the compiled effect graph. Successful plugin writes are exercised
in CreateInstance, before SDK change notification becomes active; invalid writes
are exercised inside InstanceChanged without introducing recursive edits.

`strings_paths` declares only the two text controls and four file/directory
controls. To qualify native paths through the application, set
`MONDRIAN_OPENFX_PRODUCT_BINARY` to the current `mondrian.exe`,
`MONDRIAN_OPENFX_SESSION_PROBE_BINARY` to the built SessionProbe binary and
`MONDRIAN_OPENFX_SESSION_PROBE_MODE=strings_paths`, then run:

```powershell
cargo test -p mondrian-app --all-features --lib native_path_resource_draft_cancel_undo_save_reopen_preserves_output_pixels -- --ignored --nocapture
```

This checks external-only resource contracts and their UTF-8 bounds, native
open-picker service routing, cancellation, typed new paths, one-step Undo/Redo,
clearing to the empty SDK String, Unicode `.mdp` save/reopen and real
compiled-graph Float32 pixels.
The picker service is simulated; physical OS dialogs and network-path response
time require separate qualification. No selected file or parent directory is
created by selection, cancellation or the owned render probe.
Existing input bytes must remain unchanged; a save-dialog sentinel detects
accidental routing to an overwrite-oriented picker. Localized input hints state
whether a path must exist or may be new.

Changed paths with an existence policy are inspected by a separate product
process before the author transaction. The path acceptance above uses the actual
current product helper for this step, followed by the actual SDK render worker.
The UI remains cancellable while inspection is pending. Stale, timed-out and
cancelled results cannot commit a draft.

To qualify the inspection adapter separately, point
`MONDRIAN_RESOURCE_INSPECTION_HELPER` at the current product executable and run:

```powershell
cargo test -p mondrian-app --all-features --lib actual_product_helper_preserves_native_paths_and_reports_local_objects -- --ignored --nocapture
cargo test -p mondrian-app --all-features --lib resource_inspection_actual_host_commits_only_after_the_owned_helper_finishes -- --ignored --nocapture
```

The helper must be rebuilt with the resource inspection entrypoint; older product
binaries do not implement this mode. Supervisor fault tests use
`MONDRIAN_RESOURCE_INSPECTION_TEST_PYTHON` pointing to Python and run the ignored
`supervised_process_cancellation_timeout_and_retry_reap_the_owned_child` and
`failed_helper_responses_are_bounded_and_leave_the_service_reusable` tests.
These exercise owned-process termination, bounded responses and retry. They do
not qualify physical network stalls or every platform's process termination.

### Constant and sampled parameter time queries

The owned compound probe also supports `compound_constant_animatable` and
`compound_frame_sample`. The former changes only the descriptor's animation
capability and requires off-frame constant reads, zero derivatives and signed
integrals. The latter requires current-frame values to remain readable while
unprovided off-frame values and calculus fail without changing output pointers.
Run the ignored `native_animatable_constant_parameters_support_off_time_queries`
and `native_frame_sample_parameters_reject_unprovided_curve_queries` App library
tests with `MONDRIAN_OPENFX_SESSION_PROBE_BINARY` set to the rebuilt owned bundle.
These qualify explicit binding authority; they do not qualify animated curve
snapshots, native key enumeration or arbitrary third-party plugins.

The integration targets `product_worker_preserves_animatable_constant_query_authority`
and `product_worker_preserves_current_frame_query_authority` exercise those same
SDK assertions through the actual product executable and resident protocol.
Set the corresponding probe mode before each target. They send all six compound
bindings and verify exact output and worker reuse across two renders at frame zero.
They do not qualify seeking with animated snapshots.

Both query-authority modes also assert SDK key count, indexed lookup and search
semantics. Constant bindings report zero keys, BadIndex for every indexed lookup,
and Failed/-1 for searches in either direction. Sample-only bindings retain output
sentinels and report MissingHostFeature. Nonfinite searches reject with Value and
retain the index sentinel. These are empty/snapshot-absent contracts, not animated
key enumeration qualification.


### Complete-selection interpolation history probe

`curve_group_interpolation_authoring` extends the same owned fixture family as
`curve_group_authoring` (time) and `curve_group_value_authoring` (value). Keys stay
at frames 0/6/12 with values 1/2.5/3, beginning as Linear. One stable-ID group
request applies Auto or Continuous. Every SDK key/value query must retain those
exact coordinates. The fixture samples frame 3 for output, independently checks
the derivative by symmetric value queries, and integrates with Simpson sections
split at exact keys and the clamped tail. No quadrature tolerance is relaxed.
Continuous constraint changes need not change otherwise collinear geometry.

After rebuilding the current product and SessionProbe fixture, set the product
and fixture binary variables described above and the mode to
`curve_group_interpolation_authoring`, then explicitly run:

```powershell
cargo test -p mondrian-app --all-features --lib native_effect_group_interpolation_undo_save_reopen_preserves_queries_and_output -- --ignored --test-threads=1
```

The test also checks complete-set refusal, one author generation/Undo, saved
undone state retaining live Redo, and Unicode archives reopened in fresh sessions
with empty history and identical shared-graph native pixels. Time/value sibling
probes must still pass after fixture changes. This fixture mode describes the
intended acceptance; it is not itself a receipt of a successful run.

### Joint time/value history probe

`curve_group_transform_authoring` admits only the original 0/6/12-frame,
1/2/3-value snapshot or the jointly translated 0/12/18-frame, 1/2.5/3.5-value
snapshot. A partial axis update fails the SDK fixture. The existing independent
finite-difference derivative and split Simpson integral checks apply unchanged.
The App test `native_effect_group_transform_undo_save_reopen_preserves_queries_and_output`
uses one canonical TransformMany request for Auto and Continuous constraints,
checks collision refusal without value mutation, and verifies native pixels,
one Undo, saved live Redo and fresh Unicode reopen. Explicitly rebuild product
and fixture and execute this ignored test before claiming qualification.

### Declared-default reset history probe

`curve_reset_authoring` accepts the original constrained three-key snapshot or
an unkeyed declared scale default of 1. SDK queries verify zero keys, unchanged
out-of-range key-time outputs, failed-search index -1 in all three directions,
constant off-frame values, zero derivative and exact integral. Curve SDK writes
remain rejected; a reset constant accepts unchanged instance-local initialization
without authoring the Project. Native output samples frame 3, so reset must
change actual pixels.
The App test `native_effect_parameter_reset_undo_save_reopen_preserves_queries_and_output`
uses the existing parameter write action for Auto and Continuous, rejects locked
and stale targets and redundant reset, restores complete controls/IDs with one
Undo, saves the undone state retaining live Redo, and reopens both Unicode
archives in fresh sessions. Rebuild product and fixture and explicitly execute
the ignored test before claiming qualification; the four group sibling probes
must remain green.


The CPU admission/geometry probe modes are `host_capabilities`,
`canonical_progressive`, `cpu_unsupported_descriptor`, `cpu_unsupported_create`,
`cpu_unsupported_change`, `bootstrap_required`, `bootstrap_skip`, and
`bootstrap_error`. They inspect actual host/native action properties and enforce
bootstrap ordering, progressive fields, non-square canonical project coordinates
and refusal before CPU rendering. Coordinate-sensitive asymmetric HDR/alpha
pixels are compared with an independent reference through resident and compiled
graph execution. The untouched official Basic has no OfxSetHost export and
continues to qualify optional-export absence independently. These probes do not
claim the full GPU/context/vendor/performance matrix.

## Mixed API binary admission

`mixed_api` exposes unknown API entries around image API v2 and the actual Filter
at original export index 2. Unsupported callbacks abort if reached. Run
`product_worker_skips_unsupported_apis_and_preserves_original_export_indices`
with this mode to qualify discovery, native description, repeated resident
teardown, same-frame edits/seeks and the sole compiled graph against the
independent gain oracle. `unsupported_api` exposes only unsupported entries;
`product_discovery_admits_an_empty_supported_api_intersection` qualifies a
successful empty discovery and refusal to describe a nonexistent supported Filter.

## Negotiated output alpha

The owned `output_alpha` wrapper defines a static Choice that negotiates Straight,
Premultiplied and Opaque output through GetClipPreferences. Source metadata must
stay Straight; Output clip and fetched image metadata must match the preference.
The resident/compiled-graph test exercises same-frame representation edits,
seeks, repeated session teardown, negative/HDR RGB, zero coverage and positive
tiny alpha against an independent pixel oracle. Raw Straight signed/over-one
alpha is preserved. Separate failure modes require refusal of invalid metadata,
nonfinite output, finite division overflow, zero-alpha emission and Premultiplied alpha outside the
canonical normalized-coverage domain; this last domain is a product adapter
limitation, not a normative OFX Float restriction. Any error retires the worker
without exposing staging output. These tests are not a performance receipt.

## Actual resident CPU performance gate

`official_basic_production_resident_steady_frame_performance_gate` is an ignored
release-only test against the actual product resident worker and untouched
official Basic bundle. It requires explicit dimensions, FPS numerator/denominator,
per-effect frame-budget percentage, excluded warmup and sample count. Its public
render timer includes validation, fingerprints, copies, native work, IPC and
returned raster allocation; setup/shutdown are separately recorded. Every frame
has an independent asymmetric HDR/negative/alpha gain oracle outside the timer,
and a changing source pixel prevents stale-output success. Record raw samples,
p50/p95/p99/max and require zero stage-budget misses and zero render/oracle errors.

Use the sole `scripts/validation/collect-native-perf-context.py` schema-v1 receipt
with the actual OpenFX worker/reference/test-executable triple, completed release
build commands/transcript and optional external official Basic source receipt.
Set `MONDRIAN_NATIVE_PERF_CONTEXT`, `MONDRIAN_PERF_WORKTREE`,
`MONDRIAN_OPENFX_REFERENCE_BINARY`, `MONDRIAN_OPENFX_PERF_WIDTH`,
`MONDRIAN_OPENFX_PERF_HEIGHT`, `MONDRIAN_OPENFX_PERF_FPS_NUM`,
`MONDRIAN_OPENFX_PERF_FPS_DEN`, `MONDRIAN_OPENFX_PERF_STAGE_BUDGET_PERCENT`,
`MONDRIAN_OPENFX_PERF_FRAMES`, `MONDRIAN_OPENFX_PERF_WARMUP` and a unique
`MONDRIAN_PERF_OUTPUT`. Do not set any SessionProbe mode. Current source hashes,
Cargo.lock/build transcript and selected artifact hashes must match the receipt.

This is a hot-buffer public-host baseline, not uninterrupted transport throughput:
the complete correctness oracle touches both buffers between samples. Full NLE
performance acceptance also needs paced decode/effects/composite/present, sustained
memory/CPU and seek/cancellation latency on declared hardware. A 100% stage share
reserves no frame budget for other pipeline stages. No measurement is established
by adding this ignored test, a debug build or a changed budget after a failure.

## Early image memory and unknown long API qualification

`bootstrap_memory` calls the actual exposed ImageEffect suite during OfxSetHost,
allocates host-owned image memory with a null instance handle, locks/writes/checks/
unlocks/frees it, then follows the normal bootstrap count/get sequence. The source
test repeats fresh inspection/teardown in a supervised child; public integration
also checks native resident and sole compiled graph parity. `mixed_api_long`
exports an unsupported printable API name longer than 63 bytes at index 0, an
unsupported ImageEffect API version at 1 and the real Filter at original index 2.
All unsupported callbacks abort if reached. The fixture has distinct identifiers.
Source inspection and final public native/graph tests must remain GREEN after
the original API bound/native-header rejection RED. UTF-8 API naming is not
asserted as a normative requirement by this fixture.


### Raw Float association qualification

`output_alpha` drives native metadata and independent raw finite outputs,
including division-overflow values that remain valid while associated, signed
and above-one alpha, and zero-alpha emission. `source_alpha` checks both Source
clip and image metadata against the authored alpha choice before Basic renders;
the product supplies each canonical Core association through immutable native
preparation. A public integration fixture chains raw native output through real
disk cache reopen, transparent nested composite, explicit Opaque delivery and
stock OCIO RGBA8 output. These are product behavioral qualifications, not blanket
OpenFX 1.5.1 or arbitrary vendor acceptance.


### Actual image metadata qualification

`image_uid` reads Source and Output image UniqueIdentifier independently, checks
multiple fetches in the same action, and caches a source pixel analysis under
that label. Equal-time changed input, seeks and a replacement native session
must invalidate the analysis. A fixture-only identifier export allows the
supervised source test to inspect exact labels while keeping the module loaded
across session replacement. `image_field` checks FieldNone on both actual image
handles independently of Render argument and clip fielding checks. Product
resident tests compare raw Float pixel oracles across repeated frame bindings.


### CPU thread and mutex qualification

Owned SessionProbe modes are independent behavioral oracles:

- `mutex_contract`: distinct real handles; initial recursive count two; recursive
  lock/trylock; foreign trylock failure without count mutation; plugin-created
  threads update a protected counter; destroy/invalid-handle rejection; repeated
  slot reuse cannot revalidate an old handle.
- `mutex_negative`: negative and INT_MIN initial count accepted with exclusion;
  INT_MAX initial count is usable without an initial O(count) lock loop.
- `mutex_lifecycle`: destruction invalidates a foreign lock attempt and wakes
  an already waiting call without dangling state or a join hang.
- `thread_contract`: one truthful CPU allowance, physically separate callback
  thread, complete batch before return, actual callback index/spawned status,
  plugin-created thread TLS exclusion, nested call ErrExists and UINT_MAX request
  bounded by the allowance; native parameter reads on the callback thread agree
  with the main thread's value at the same time.
- `mutex_capacity`: product policy, 1024 live slots then ErrMemory; destroying
  them restores admission on later frames. This is separate from normative suite
  semantics.
- `thread_concurrent`: two plugin-created/calling threads compete for successive
  batches. The second callback depends on the first caller returning; the first
  accepted caller must receive its own completion, without a second result
  replacing it. Sixty-four rounds stress the publication/acknowledgement window.
  Race scheduling is nondeterministic, so this is a regression control, not an
  unconditional RED claim against every old run. It uses no thrown callback or
  sleep to force a timing threshold.

Source tests reuse the bounded qualification child, existing NativeSession API,
independent pixel oracle, equal-time rebinding, seeks and two native owners.
The four normative modes can run real behavioral RED before applying the suite
fix, against the complete preceding Float+image-identity stage. Concurrent
completion provides a stress control; capacity and storage tests qualify the
newly declared owner budget. Product tests use the actual
resident helper, assert raw pixel bits and retain the same valid worker.
`thread_hang` qualifies parent cancellation, process termination/reap and frame
preservation while the separately spawned callback is blocked for five seconds.

Measure the release resident Basic gate again after this stage, excluding warmup
and retaining the machine/source/binary receipts. Report suite callback dispatch
separately from ordinary Basic, which may use its own one-thread shortcut. No
multi-CPU throughput claim follows from the one-CPU suite tests.

## Windows active catalog shutdown controls

Two test-only modes block inside actual native callbacks after validating the
real host and flushing the native process PID to
`MONDRIAN_OPENFX_CATALOG_NATIVE_STARTED`: `catalog_discovery_block` blocks in
`OfxSetHost`, and `catalog_describe_block` blocks in `kOfxActionDescribe`.
Neither mode completes automatically. The official Basic target is unchanged.

The two ignored Windows App Host controls select the probe through the existing
product installation action. They retain the actual child process and catalog
worker thread handles before dropping the Host, then require both native objects
have exited. Registry revision and independently persisted preference bytes must
remain unchanged. Only this actual named execution can qualify the controls;
compilation or merely having these modes in source does not constitute PASS.

Run each exact control in a fresh isolated libtest process with a matching
absolute `MONDRIAN_OPENFX_WORKER_PATH`, rebuilt
`MONDRIAN_OPENFX_SESSION_PROBE_BINARY`, the respective
`MONDRIAN_OPENFX_SESSION_PROBE_MODE`, and a unique absent absolute
`MONDRIAN_OPENFX_CATALOG_NATIVE_STARTED` path:

```text
app_ui::host::openfx_catalog_shutdown_qualification::active_discovery_drop_settles_catalog_without_publication
app_ui::host::openfx_catalog_shutdown_qualification::active_describe_drop_settles_catalog_without_publication
```

Use `--ignored --exact --test-threads=1 --nocapture`. The external owning runner
must impose its own process deadline and preserve/clean identified owned native
processes on failure. Failure unwinding performs only best-effort process
termination and native handle closure; it does not wait or invoke a second
possibly blocked Host destructor. Forced cleanup never converts failure to PASS.
Successful execution drops the real Host exactly once and observes both retained
native objects already settled. This does not qualify foreign descendants,
termination-error recovery, hard UI latency bounds, or another platform.

## Candidate legacy Render priority conjunction controls

These new owned modes use the existing complete CPU Float Filter Render path;
no product IsIdentity query or capability is added.
`legacy_priority_render_fatal_error` posts Error and returns ErrFatal in Render
before Output fetch. `legacy_priority_roi_failed_error` posts Error and returns
Failed in ROI, aborting if Render is wrongly called. Both leave staging untouched.
`legacy_priority_end_failed_error` posts Error and returns Failed in EndSequence
only after real Basic Render produces complete finite 1.5x pixels: its PRIVATE
staging is written, but failure cannot publish completion/alpha. Message posting
failure aborts rather than aliasing the expected generic CABI5. Private guard state
is isolated to these new modes, with no exported/versioned counter or product state.

`legacy_priority_error_only` posts Error after successful Basic 1.5x Render with
complete finite output and successful EndSequence. It must remain UserBlocked,
not yield a successful frame. Unchanged author remains early-blocked; re-entering
Render while Error remains aborts. Actual scale2 parameter InstanceChanged clears
Error and resumes on the same owner with exact 2x output. Clip notifications do
not clear Error. Original `aux_error` Create/InstanceChanged early block/recovery
code and all old assertions remain byte-exact.

Three negative direct ABI controls require exact Rejected(5), completionUNSET0,
alphaInvalid-1, actual decoded persistent Error, precise untouched/written staging.
Actual product controls require WorkerFailed("native status 5"), next exact
Unavailable("native session has been retired"), immutable Source, no new owner,
and successful/idempotent shutdown. Positive controls require same-owner repair.
Prepared controls only: root owns fresh native producers and actual Job RED/GREEN.

## Complete current Source native control

With the pinned official SDK checkout configured above, build the tracked
`SourceImageExecution`, `Basic`, `RetimerProbe` and `NamedInputBindings` CMake
targets. The first links the current HostSupport/adapter and accepts:

```text
SourceImageExecution RETIMER_MODULE RETIMER_BUNDLE BASIC_MODULE BASIC_BUNDLE
```

Use the actual module under each bundle's `Contents/{Win64,Linux-x86-64,MacOS}`
directory. Run under the existing bounded lab owner; run `NamedInputBindings`
separately. No modified Basic implementation or private Product feature is used.
Windows passes the tracked CMake target. Linux passes the same caller/native
sources with C++17/O2 and the pinned SDK's untouched Basic source; the Linux CMake
entry itself and macOS hardware remain unverified.

The caller exercises context0 Filter and context2 Retimer through the singleton
Source Clip table. Sixteen owners each process seven steps, including
padded/signed allocations, exact support refinement within one pixel enclosure,
off-viewport/empty support and same-owner PAR/scale change/restoration: 112 complete
outputs, 96 nonempty and 16 empty. Basic gain2 covers Straight/PM;
the owned probe covers all three associations, fractional temporal reads and unit/
PAR/nonuniform-scale sampling. Exact metadata, independent HDR/Float pixels,
immutable input backing, output-grant denial/recovery and owner retention are
checked. Empty support supplies no dummy image or target allocation. The separate
header control checks exact spatial notification and time-only non-notification.
Windows/Linux pass at `785dfbbd`. Wire32 also connects Core's existing borrowed
`EffectFloatImageInput::{Viewport, Complete}` to the original resident owner,
using one Source table for both forms. The public `openfx_general` case
`complete_current_source_uses_original_bank_and_filter_owner` requires the normal
Product, GeneralProbe in domain-query mode and untouched Basic in
MONDRIAN_OPENFX_REFERENCE_BINARY. It checks actual General output plus padded,
tiny and empty Source, both first-use orders, PAR/scale changes, one Filter owner,
immutable pixels/author and output lifetime. Run with its exact qualification
entry under the bounded lab. The existing public identity-current case separately
checks actual IsIdentity actions and default Render on the unified Source path.
At `eedbe3eb`, the same Source case also rejects inconsistent grid, reference
collapse and missing support before native entry, then requires the original
owner and next serial. The generic preflight-input disposition preserves a
healthy instance; interrupted input failure and owner stop still retire it.
At `3a9143c6`, the same actual Product case additionally executes the original
compiled scalar schedule: General→Basic for eight geometry/empty/sampling rounds,
and padded negative-origin Basic→builtin Grain→Basic at both sampling settings.
The General calibration image encodes its native Render count: a reference Render
and the subsequent whole-prefix Render must advance it once each. Project
geometry stays fixed while image sampling changes; changing project PAR would
correctly reprepare the owner. Grain uses its real amount ParameterId and Float
value, rather than an OFX Double or a project default. Exact pixels/support,
two native actions and owner continuity are checked. W/L pass this body, the
historical/shared producer controls and Basic query/sampling regressions. Core's
full509 and related Renderer148 also pass; these are functional qualifications,
not comparative performance or broad vendor evidence.

Conditions/results live in the capability matrix and ADR0017. Nonempty authored
NLE, whole-prefix metadata/layout admission and Product/Core Retimer complete
temporal Source remain open. No macOS execution, GPU, RT or performance
qualification is implied.

## General named-input native controls

`general_probe.cpp` and `general_execution.cpp` are independent owned BSD controls,
not vendor compatibility evidence. Build the probe as an OFX shared module and
link the execution caller against the same-source native HostSupport/adapter
(`render.h`; C++17, optimized; vendor/include, vendor/host/include and host include
paths). Windows additionally links shell32; Linux links pthread/dl. Invoke
`GeneralExecution MODULE_PATH BUNDLE_PATH` under the existing bounded lab owner.
Use the current native archive; an older metadata ABI cannot qualify this caller.
Run existing TransitionExecution/RetimerExecution too.

The General caller uses context4 and actual names, three independent temporal/
PAR/alpha/HDR inputs, read-only alias identity, a reordered packet and third-port
geometry notification. It checks missing/unknown/duplicate/Alpha-only binding
refusal, output overlap, cancellation and memory-refusal recovery. Zero-input
General keeps optional Source disconnected and refuses the legacy render entry.
The ordinary parameter named Transition remains plugin-editable. These C ABI checks
alone do not qualify Rust resident/Catalog/graph General, vendors or macOS/RT/GPU.
The additive metadata entry checks same-epoch parameter/Clip inventory, declaration
order, capabilities copied before teardown, callback refusal and the original ABI.

`GeneralExecution` also checks six valid time-domain modes and eight invalid/error
modes. Default ignores residual outArgs, excludes optional inputs and supports an
unbounded domain without required inputs; handled domains include a legitimate
single frame and parameter-driven updates. The probe consumes mapped/unmapped
Output ranges during Render and separately verifies unchanged Timeline bounds.
Missing/partial/NaN/reversed/dimension/error/infinite-point results refuse before
Render/output writes. Valid finite/unbounded input-range edits update the same
owner through the original Clip notifications. NaN/reversed/infinite-point input
ranges refuse atomically; the last valid range and healthy owner recover. New
owners also admit genuinely unbounded metadata. Transition retains the same
nominal-range semantics independently from immutable names/representation.

The focused App target `cargo build -p mondrian-app --test openfx_general --profile test`
reuses the original General native fixture through the ordinary public library.
Run each selected ignored case exactly once under the bounded lab owner, with
`MONDRIAN_OPENFX_GENERAL_BINARY`, mode (`normal`/`zero`/`source-free`), same-source normal Product,
and the exact child/body-entry variables required in `tests/openfx_general.rs`.
Three inputs exercise the original Core named service/bank, temporal/PAR/alpha/HDR,
seek/geometry and Source failure/cancel recovery; zero inputs exercise NoImage.
Resident baseline cases pass on Windows/Linux at `7a519101`; `420282b2` additionally
passes both cases in default and `MONDRIAN_OPENFX_GENERAL_DOMAIN_CASE=handled`
modes against matching normal Product/parent builds. At `c382aa7e`, all three cases
pass both domain modes on Windows/Linux. `source-free` declares only Output and
tests public NLE parameter history, same-process project save/reopen, an explicit
non-integer clock and Preview-renderer/Export Float working pixels. Its bounded
runner must create a private application-data directory and pass the same path in
`APPDATA` and `MONDRIAN_OPENFX_GENERAL_APP_DATA`; the fixture refuses ambient data.
The `zero` case separately retains a declared, disconnected optional Source.
These cases do not qualify image-input NLE recipes, the actual UI controller or
cold-process Catalog restore. This target does not inject the
private allocation fault or observe private description notices: the original
libtest wrappers retain those assertions, with Windows qualification at `fdc16e2b`.
No extra Cargo feature, alternate graph executor or platform exclusion is used.

`general_nominal_input_ranges_update_without_recreating_owner` uses the same
public target, current GeneralProbe, `normal` mode and normal Product, with
`MONDRIAN_OPENFX_GENERAL_RANGE_UPDATES=1`. Run once in default mode and once with
`MONDRIAN_OPENFX_GENERAL_DOMAIN_CASE=handled`, retaining exact body-entry and
bounded-owner checks. Rebuild the owned probe when changing its requests; a
matching Product/test parent alone cannot update an old native module. The case
keeps geometry fixed, checks actual mapped/unmapped range properties and owner
reuse across finite/unbounded/finite updates, and requests finite positive and
negative times beyond 32-bit spatial sentinels. Wire31's signed infinite strings
are restricted to nominal range endpoints; query/render times remain finite.
Windows/Linux pass at `e9ad9c7b`; macOS remains source-only unverified.

The paired `complete_producer_is_shared_by_cold_regional_native_inputs` case uses
`general_probe.cpp` and `shared_source_probe.cpp` as real native modules. Compile
both with C++17, the tracked `crates/mondrian-app/native/openfx/vendor/include`
headers and threads, into their `.ofx.bundle/Contents/{Win64,Linux-x86-64,MacOS}`
binary paths (MSVC `/std:c++17 /EHsc /LD /O2 /MD`; Linux `-shared -fPIC -O2 -pthread`). Pass their
paths in `MONDRIAN_OPENFX_GENERAL_BINARY` and `MONDRIAN_OPENFX_SHARED_SOURCE_BINARY`,
set `MONDRIAN_OPENFX_GENERAL_MODE=domain-query` and point
`MONDRIAN_OPENFX_TEST_HELPER` at the matching normal Product. The bounded runner
sets `MONDRIAN_OPENFX_QUALIFICATION_CHILD` to the exact case name and supplies a
fresh `MONDRIAN_OPENFX_QUALIFICATION_ENTRY` path; run the public target with
`--exact --ignored --test-threads=1`. Run unit sampling with the sampling variable
unset, then a separate process with `MONDRIAN_OPENFX_SOURCE_DELIVERY_SAMPLING=par`.
This qualifies one finite-owner recipe shared by cold ROI/full/two named inputs,
not arbitrary NLE recipes. It checks one actual producer DSP/backing, exact domains,
HDR/Float alpha, original owner/parameters and failure/cancel/recovery. Native cold
and full mappings may differ; UID/content and live leases, not equal addresses,
define the view checks. Windows/Linux pass; macOS is source-only unverified.

Linux jobs1/opt0/debug0/CGU16 focused compilation peaked at 2.33 GiB owned RSS and
completed. The preceding huge App libtest CGU256 attempt reached 3.39 GiB and was
stopped by the original low-memory guard; these different workloads are not a
controlled performance comparison. Current Linux full-App regression remains
unqualified. Windows bare full-App exited twice with STATUS_INVALID_HANDLE before
General; exact/predecessor controls and the complete explicit-empty-filter launch
passed, but the original exit's root cause remains open. Keep those conditions
separate rather than replacing the original launch or loosening its checks.

### Native Metal buffers on macOS

Build the `FramePreparation` target and run
`FramePreparation metal-gain <binary> <bundle>` using the Blackmagic Resolve
OpenFX SDK Gain 1.0 sample built for the Mac's architecture. The test requests
Metal for one full-frame Float32 RGBA Filter, checks budget refusal before
Begin / Render / End, then checks signed HDR pixels and alpha across repeated
renders on the same instance. Use `metal-gain-named` with the same bundle to
exercise deferred named Source, one combined output reservation, and exact
full and regional publication. `metal-unavailable` accepts a CPU-only Natron
Misc bundle and checks that explicit Metal selection is refused.

For the supervised product-worker check on macOS, build the normal Mondrian
binary and the App library test runner from the same revision. Set
`MONDRIAN_OPENFX_PRODUCT_BINARY` and `MONDRIAN_OPENFX_METAL_GAIN_BINARY`, then
run the ignored `metal_filter_uses_normal_worker_and_combined_output_budget`
test. It verifies the original worker IPC and image budget on full, cropped
and empty requests and checks the published pixels.

On macOS, launch Mondrian with `MONDRIAN_OPENFX_BACKEND=metal` to opt in for
Filter descriptions that declare optional Metal, current Source, and no
required frame order. The worker must acquire a real Metal queue. The
qualified path uses full Float32 RGBA Source and Output images, with optional
cropped publication. The default backend is CPU. To exercise actual Preview and
published Float32 EXR on M4, also set `MONDRIAN_OPENFX_TEST_HELPER` to the same
product binary and run the ignored
`blackmagic_metal_filter_runs_in_preview_and_publishes_float_exr` test.

### Native OpenCL buffers

Build the OpenFX Support GPUGain 1.0 sample with OpenCL support on the
host under test. For the OpenCL buffer checks, run
`FramePreparation opencl-gain <binary> <bundle> com.OpenFXSample.GPUGain`
and repeat with `opencl-gain-named`. The optional final argument selects the
Effect descriptor in the supplied bundle. Both modes retain the same
Float32 pixel, alpha, budget and ownership checks.

For the queue import identity check, run
`opencl_full_image_carries_the_worker_queue_import_identity` in the App test
binary with the matched Product. Set `MONDRIAN_OPENFX_OPENCL_BUFFER_IMPORT_IDENTITY`
to the selected device's independently queried JSON with 16-byte
`device_uuid` and `driver_uuid` arrays and the reported `import_handle`
(`opaque_fd` or `opaque_win32`). For `gl_opaque_fd` and `gl_opaque_win32`, use the
Vulkan device and driver UUIDs. The worker then opens the matching GL share
context before creating the OpenCL queue. This App check still publishes
through the raster target.

To test a GPU output loan, build `VulkanOpenClOutput` with
`MONDRIAN_TEST_VULKAN_OPENCL_OUTPUT=ON`. Pass the DeviceDepthProbe binary and
bundle, then the Vulkan device UUID and driver UUID as 32 lowercase hex digits
each. Use an accessible X11 display for the Linux GLX route. The test covers
raster output before the loan, matching and mismatched identities, and Vulkan
readback. To repeat with the unmodified OFX Support GPUGain 1.0 sample, build
its OpenCL body with `OFX_SUPPORTS_OPENCLRENDER` and pass its binary and bundle
with `com.OpenFXSample.GPUGain` as the final argument after the UUIDs.

For Product Preview and Float32 EXR, select `MONDRIAN_OPENFX_BACKEND=opencl`
and set `MONDRIAN_OPENFX_SUPPORT_GPU_GAIN_BINARY` to the sample binary.
Set both `MONDRIAN_OPENFX_TEST_HELPER` and `MONDRIAN_OPENFX_WORKER_PATH` to
the same normal Product executable, then run the ignored
`support_opencl_gpu_gain_runs_in_preview_and_publishes_float_exr` App test.

The default is the small pixel smoke test. Set `MONDRIAN_OPENFX_GPU_GAIN_EXTENT`
to `1080p` for Preview and Float32 EXR, or `uhd-half-preview` to render a UHD
project at half Preview resolution. The `uhd` and `uhd-export` modes exercise
full-resolution Preview with a queued export between requests, or Export
alone. Full Float32 UHD passes the Standard profile on Windows, Ubuntu and
Apple Silicon with supported OpenCL hardware. Larger raster worksets must
fit the active Effects grant.


### Device clip depths

Configure with `-DMONDRIAN_TEST_DEVICE_DEPTH_PROBE=ON` and build the
`DeviceDepthProbe` target. Set `MONDRIAN_OPENFX_DEVICE_HALF_BINARY` to the
built probe. Point `MONDRIAN_OPENFX_PRODUCT_BINARY`, `MONDRIAN_OPENFX_TEST_HELPER`
and `MONDRIAN_OPENFX_WORKER_PATH` at the same normal Product executable.
Run the ignored `native_device_half_preserves_viewport_and_regional_pixels`
and `device_half_filter_runs_in_preview_and_publishes_float_exr` tests.
Run each `MONDRIAN_OPENFX_DEVICE_HALF_CASE` separately (`float-half`,
`half-float`, `half-half`) with `MONDRIAN_OPENFX_BACKEND=opencl` or `metal`.
The OpenCL kernel reads and writes Half storage with Float32 arithmetic.
For the native viewport and regional test, set `MONDRIAN_OPENFX_DEVICE_HALF_UHD=1`
to use a 3840×2160 Source and verify every output pixel. For the Timeline
Preview/EXR test use `MONDRIAN_OPENFX_GPU_GAIN_EXTENT=uhd` and
`MONDRIAN_OPENFX_GPU_GAIN_PROFILE=professional` for the full-size exercise,
or `uhd-half-preview` with the default Standard policy for 1080p Preview
of a UHD project.
