# GPU-Native Renderer

This document describes the production GPU direction. Timeline compositing has
one typed CPU/GPU family: scalar CPU paths remain correctness references and
reported fallbacks, while GPU work enters through renderer-owned ColorFrame,
`GpuFrameCompositor`, and Viewer/Export execution Sessions. The removed
untyped RGBA8 `RenderPipeline`/`FrameCompositor` prototypes are not alternate
production paths. UI rendering remains independently owned by
`mondrian-ui-renderer`.

The working compositor starts from transparent black. The first scheduled Layer
uses the existing immutable zero texture as its accumulator input; its destination
is cleared in the same render pass that draws the Layer. An empty plan explicitly
clears its output. A nonempty plan does not clear an unused initial accumulator.
Opaque viewer or export backgrounds are explicit downstream presentation or
delivery operations; they are never baked into the shared GPU Program frame.

## GPU color execution ownership

`GpuColorExecutionSession` is the public owner-scoped GPU color Interface. Its
four semantic facets are source, working, Program Output, and monitor; all
facets share one internal runtime, shader/backend caches, frame-id namespace,
resource table, and exact-contract texture pool. Export records nested working
conversion and Program Output through this Session and receives only the output
handle, optional requested readback, and aggregate diagnostics. It cannot
borrow the frame table or backend caches. `GpuVisualFrameExecutor` accepts the
same Session, preserving resident visual output without a transfer.

`RenderGpuOutputBoundaryRuntime` and owned backend contexts are private
Implementation. Existing references below describe that internal recorder,
not a product-level App/Export Interface. The hidden `color::qualification`
Adapter exposes exact internals only to ignored real-device gates that must
measure cache reuse and resource residency. Production code cannot use it.

Generated OCIO programs use the same validated Naga IR for all GPU backends.
The translator removes frontend-generated scalar-array copies only when their
initializer is an immutable constant and every use is a scalar read with no
write or pointer escape. Dynamic indices and the original constant payload are
preserved; authored arrays, whole-array value copies, and unsupported side
effects retain their original storage. This prevents per-pixel copies of OCIO
lookup tables without changing processors, resource bindings, precision, or
color authority. The resulting IR still passes the ordinary full validator.

## Viewer execution retirement

`ViewerGpuExecutionRuntime::into_retirement` consumes recording/upload authority
and returns a poll-only `ViewerGpuExecutionRetirement`. Runtime construction
prepares every fallible GPU component and bounded upload state before spawning
the upload worker; only move assembly follows successful spawn. Retirement
disconnects both upload admission and the bounded result receiver, retains the
actual JoinHandle and GPU envelope, and joins only an already finished worker.
Late map callbacks may retain return-channel senders and cannot hold worker exit
hostage. Repeated polls preserve the same typed terminal receipt.

The receipt closes Renderer-owned native copy fences and the upload worker only.
Window/Headless still own submission lifecycle and the independent whole-queue
barrier. Joined upload panic is safe release but unhealthy qualification; typed
native device removal is also preserved as a fault. An ordinary progress-channel
disconnect is not a Renderer retirement. Final owner release invalidates its pool
generation so escaped presentation/encoder leases cannot repopulate a retired
cache; admission closure itself does not prematurely evict retained resources.

Generation teardown has an explicit foreign-resource ordering contract. Window
and Headless retirement first release staged, active, completed, quarantined, and
published frame owners that can retain FFmpeg `AVFrame` leases. The native D3D12
backend likewise clears its wgpu-pending, direct-fence-pending, and poisoned source
tables while its qualified FFmpeg device root and wgpu/raw D3D12 device and queue
leases are still alive. Only then may the renderer runtime and device envelope be
dropped. This order applies to successful shutdown, deadline expiry, and device
loss; Rust field order is only a fallback, not the primary teardown mechanism.

Native encoded input accepts both RGBA16F and RGBA32F without inserting a
conversion to half precision. Compact-YUV and native materialization currently
produce the product RGBA32F intermediate and feed the same OCIO input boundary.

App's shared `ViewerGpuStartupOwner` covers the interval before a complete
Window/Headless Adapter exists. It starts the sole progress owner with retained
device/queue handles and immediately owns any successfully constructed Renderer.
Failure or unwind transfers that exact partial envelope to the existing progress
worker; absence of a Renderer is explicit, not an invented upload-worker receipt.
No UI Window/Surface or second reaper thread enters the envelope. Window callers
establish this guard before Preview waker installation or old-generation reopen
retirement, not merely inside the session constructor. All remaining UI assembly
precedes activation and publication of native decode authority. Headless prepares
fallible CPU-only timing metadata before worker creation. Successful activation
moves the progress/Renderer pair once and clears the guard's device/queue handles,
so an initial-window guard cannot pin a later-retired device during the event loop.
Reopen retirement spends the existing validation deadline, never a fresh timeout.

This guard is a lifetime-safety prerequisite, not complete startup qualification:
ordinary failure still uses asynchronous Drop. Owning failure propagation and
public terminal receipts must close the remaining constructor/bind/campaign seams
before such a failure can claim synchronously verified cleanup.

## Working Float Policy

`working_float_policy` is the single Renderer Module deciding the transient
scene-linear GPU storage representation. Its Interface separates project
working-color identity from `Rgba16Float`/`Rgba32Float` execution storage and
publishes an immutable `GpuWorkingFloatDecision` with the exact reason and
admitted report fingerprints. Viewer compositing/spatial processing,
`GpuVisualFrameExecutor`, nested Export working transforms, and their active
resource estimates consume the same decision. Both execution records carry it;
Export retains it in job diagnostics. A recorded working handle whose texture
format differs from the decision fails before it can be described as a valid
Viewer or Export result.

The production decision remains RGBA32F. RGBA16F is eligible only when a sealed
independent end-to-end quality report, a same-device same-suite performance
report proving lower p95 GPU time and active bytes, and complete Float16
qualification of compositor, Effects, AlphaMask, heterogeneous execution, and
Viewer/Export parity are all present. Missing, mismatched, failed, or
non-beneficial evidence selects RGBA32F; memory pressure is never permission to
reduce precision. The current Effects GPU lowering and heterogeneous
CPU-prefix/GPU-suffix Implementation are Float32-only, so their explicit
contracts remain qualification blockers rather than being mechanically
relabeled.

Device creation resolves the fixed product working texture through one adapter
admission seam. The adapter must report `COPY_SRC`, `COPY_DST`,
`TEXTURE_BINDING`, and `RENDER_ATTACHMENT` for that exact format. RGBA32F also
requires `TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES`, which Viewer, Headless,
and standalone/Export device constructors explicitly enable. A supplied device
that omitted the returned feature is rejected by
`ViewerGpuExecutionRuntime::new` before any pipeline is created. Unsupported
adapters therefore produce a typed admission error; they do not enter wgpu
validation, silently select RGBA16F, or claim a CPU fallback as GPU execution.

Before a Window device generation is published, startup resolves the active
production Program Output and monitor contract and prepares its exact OCIO
device objects in that generation's `ViewerGpuExecutionRuntime`. Headless
cold-activation validation uses the same production method and candidate
contract. The method fills the runtime's existing output cache without frame
allocation or command recording, so it introduces neither a second color
planner nor a second submission lifecycle. Pipeline preparation stays ordered
with generation startup; it is not dispatched beside the active device-poll
worker because driver pipeline creation and wgpu polling can contend on Linux.

Renderer unit tests that create independent native devices share one bounded
process admission, including timestamp tests that request a device directly
instead of constructing `GpuContext`. This prevents the parallel Rust test
harness from bypassing the bound through helper-specific device creation and
overwhelming a platform driver before an assertion can be reported. Linux uses
one exclusive test-device owner because repeated Vulkan device destruction and
creation can overlap below wgpu; other platforms admit two owners. A single
test may still validate multiple devices under that one owner. These bounds
change only test provisioning; production generation admission and retirement
evidence remain authoritative for the application.

Program Output, monitor/presentation carriers, encoded native-video sources,
Export pipe formats, RGBA32F LUTs, typed DataTextures/AlphaMasks, and the
lossless Render Cache have separate storage contracts. They do not inherit the
working-float decision. In particular, an encoded output `Rgba16Float` is not
evidence that scene-linear compositing is Float16-qualified.

The compositor records through one checked **Composite Execution Plan**. The
planner is a pure Renderer Module: it owns transformed Layer ROI, conservative
per-Layer damage, unchanged-accumulator preservation, bounded tile draws, and
pass-fusion evidence. The wgpu recorder is its Implementation and cannot derive
a second spatial interpretation. Preview and Export use this same Seam.

A bounded first Layer uses transparent clear plus scissored draws. A bounded
later Layer copies the non-overlapping complement of its damage rectangle from
the previous accumulator, loads that destination, and shades only damage. This
is required because render-pass clear ignores scissor and a ping-pong target's
untouched pixels are otherwise undefined. Full-canvas Layers retain the normal
pass. Tiles are at most 4096 pixels per axis and remain draws within one render
pass. A 4,096-tile hard limit fails before allocation. The plan reports actual
shaded pixels, avoided full-frame shader pixels, preserved-copy work, tile
draws, eliminated Layers, and fused point operations.

A checked opaque-Normal fast path removes accumulator ping-pong for the common
case. Admission requires the first contributing Layer to prove a full-canvas,
fully opaque result and every contributing Layer to use Normal blend without an
Adjustment source. The recorder then uses fixed-function straight-alpha
blending into one attachment, so it does not allocate the second accumulator,
sample the prior accumulator, or copy preserved regions. Source sampling,
affine transforms, bounded draws, and fused point effects remain unchanged.
Crop cannot establish the opaque base; non-Normal blend, Adjustment, or any
unproven base retains the general two-accumulator path. Diagnostics report both
admitted composites and avoided accumulator samples so qualification can prove
that the optimization executed without inferring it from timing.

Within the opaque-Normal path, two or more untransformed procedural solids
can share one draw when the working attachment is RGBA32Float. Each source
must have positive alpha. Only coverage-preserving grades are eligible, with
at least one effect in the stack. One record per layer and one per operation
must fit the existing uniform limit. The fragment shader evaluates the layers
in order with their own seeds and opacity, retaining the opaque RGB result in
registers. Other stacks use the ordinary draws. Diagnostics count the actual
draws and shaded pixels while retaining every executed point operation.

Its damage is intra-frame Layer-versus-accumulator evidence only; temporal
damage reuse remains unavailable until a caller can prove exact prior-output
identity and lifetime.

## Target Principle

Old model:

```text
CPU owns frame -> upload for display -> optional encode
```

Target model:

```text
GPU owns frame -> display/export consume GPU result -> readback only at explicit boundaries
```

## RendererContext / GpuContext

Linux executables establish the [graphics process startup policy](linux-graphics-process.md)
before loading Vulkan. Driver code libraries have process lifetime to avoid the
reproduced concurrent loader/ICD unload crash; this does not extend any GPU
resource owner or grant shutdown/physical qualification. Embedded renderer
consumers establish that policy in their own process entrypoint.

`GpuContext` owns shared `wgpu::Device`, `Queue`, and `Adapter`. Higher renderer contexts should own:

- pipeline caches
- bind group layouts
- texture pools
- staging buffers for explicit readback
- renderer execution-Session resource and pass lifetime
- diagnostics/profiling hooks

UI code may use `mondrian-ui-renderer`; timeline/video rendering should stay in `mondrian-renderer`.

## Texture Lifetime

- Temporary textures should come from pools keyed by size/format/usage.
- Textures handed to display/export become caller-owned or reference-counted handles with clear lifetime.
- Readback buffers are transient and must be named in code as readback/export/debug paths.
- CPU RGBA must not be the default exchange type between renderer stages.
- CPU-resident intermediate frames use `CpuColorFrame`; GPU-resident
  intermediate frames use `GpuColorFrameHandle`. The handle carries a
  `ColorFrameDescriptor`, renderer resource id, texture format, and diagnostic
  label; it does not expose CPU pixels or claim ownership of a concrete wgpu
  object outside the renderer resource table.
- Executable input and output color stages validate both bindings before GPU
  allocation or table mutation. A resident input must exist, and its frame ID
  must differ from the destination. Passthrough reuses the original frame.

The texture pool is an idle-residency optimization, not authority to allocate
an unbounded active frame. `ViewerGpuExecutionRuntime` separately holds a
`ViewerGpuExecutionResourceGrant` with a pressure-sensitive idle pool and a
pressure-stable active texture byte/count limit. Before recording,
`estimate_viewer_gpu_active_working_set()` lowers the complete Viewer request
into checked per-stage demand. It includes source upload; native-import
encoded-RGB and working outputs; heterogeneous GPU plan peak
residency; Effect-domain intermediates; Cross Dissolve branches;
Adjustment/composite accumulators; the exact spatial pyramid; Program
Output/scopes; monitor output; and display-calibration output plus its RGBA32F
3D LUT. The media-owned decoder surface remains charged to the Frame Store's
native-resource grant. An idle-pool hit still counts as active while checked
out; a heterogeneous sub-grant does not replace the enclosing Viewer grant;
and returning an intermediate to the idle pool does not authorize the next
frame.
Every scene-working term uses the policy-selected bytes per pixel. CPU source
upload demand instead uses its actual upload Implementation format, and the
display-calibration LUT retains its own RGBA32F byte contract; neither is
guessed from a generic color descriptor.

Offline deliverables use the sibling `GpuVisualFrameExecutor` Module. It accepts
only resolved working sources, typed DataTextures, already-resident nested
working handles, procedural solids, adjustments, and Cross Dissolve. The
Export Adapter owns decode and closure traversal but cannot reinterpret those
pixel domains. A whole-closure preflight selects GPU before any GPU pixel work;
nested results remain in the shared frame table, cross-working conversion uses
the same OCIO GPU runtime, and the root passes directly into the output boundary
for one encoder-pipe readback. Temporal and heterogeneous closures currently
select CPU before start.

`GpuVisualFrameExecutionResourceGrant` is independent from idle pooling and the
final output/readback grant. Before each node records, the executor adds exact
current frame-table bytes/count to conservative new upload, external-domain,
Transition, and composite demand. Arithmetic overflow or either exceeded limit
fails before allocating that node. Export freezes the grant per attempt and
reports its active high-water bytes/textures; it may not reduce precision or
fall back after GPU execution has begun.

On Linux, the common render-device opener queries the Vulkan adapter before
creating its allocator. Below 3 GiB of known device-local capacity, the
default allocator favors smaller memory blocks. Decoder surfaces and imported
frames can otherwise overlap a large allocation during seeks and playback
restart. Explicit manual block sizes, unknown capacities and larger devices
retain the caller's choice. This policy does not modify texture grants, working
precision or Viewer scale.

At the start of each Export device generation, the adapter captures the
renderer's device-local capacity when available. Before requesting native
decode, it budgets two working textures each for source and canvas against
one eighth of that capacity. Larger requests with a supported compact YUV
representation use the original planes from software decode. This leaves
room for decoder reference surfaces retained across cuts, color processing
and readback. Unknown capacity keeps normal route selection. This preference
changes neither the frozen texture grants nor frame size, bit depth or color.
The job records actual compact and native source counts independently.

Native decoded Export sources use `NativeVideoImportRuntime`, the same concrete
platform importer used by Viewer. The frozen source contract selects the GPU
input intent through `SourceColorModule`; `GpuColorExecutionSession` adopts its
working resource into the existing frame identity namespace/table. Media keeps
codec/profile, timestamp, scan and decoded-plane authority; exact observed
handle/format/sampling routes are validated by the importer. Native request or
import failure cannot substitute CPU pixels after this path starts. Source
hardware observation is counted independently from resident encode hardware.
Terminal source retirement observes actual GPU completion, consumes the native
release worker, clears the job decode context, and checks issued native outputs
are released. Resident first-frame render/surface failures are terminal even
before the first encoded packet; only pre-render adapter/session rejection may
select the separately diagnosed generic route.

Software-decoded compact YUV follows that same ownership rule. Its encoded-RGB
intermediate is acquired from the shared exact-contract pool and returned when
the submitted candidate's frame resource table clears on the next record; it
must not be removed and dropped immediately after input-color commands are
recorded. A failed pre-submit candidate returns that resource directly. Only
the compact plane transfer buffers use
the separate bounded asynchronous upload pool. A frame-local intermediate must
not bypass pooling with a direct device allocation, because deferred backend
allocator growth would otherwise re-enter realtime candidate preparation.

If bytes or resource count exceed the active grant, recording returns
`ViewerGpuExecutionError::ActiveWorkingSet` before any texture creation.
Renderer code cannot lower format precision, skip stages, or invoke a hidden
CPU path to satisfy the grant. Public estimate and runtime diagnostics make
the rejection reproducible without constructing a wgpu device. The estimate
uses logical texel bytes; driver padding, swapchain allocations, persistent
pipeline/OCIO resources, decoded CPU caches, and presentation ownership remain
separate resource contracts.

## Native Decoded Frame Import

Hardware decode and renderer texture import are separate contracts. Media owns
the decoder fact (`DecodedGpuFrameHandleKind` and frame residency), while the
device-scoped Renderer runtime owns both import support and the graph contract
for turning that exact decoder surface into a linear working frame
(`GpuNativeDecodedFrameImportSupport` / `GpuNativeDecodedFrameImportPlan`). App
code may schedule or diagnose this path, but it must not translate OS decoder
handles directly into Renderer resources or ask Platform code to probe a second
graphics device.

Native decoded surfaces are not modeled as `GpuColorFrameHandle` values because
they may be multi-plane, packed YCbCr, or packed RGB resources. Media owns the
canonical `DecodedVideoSurfaceDescriptor`: color model, chroma subsampling,
plane layout, numeric encoding/alignment, component bit depth, alpha, and native
payload eligibility. Renderer format validation and Viewer working-set estimates
derive from that descriptor rather than maintaining independent NV12/P010
switches. The renderer import contract records the decoder handle family, source texture format, source color
space, target working color space, and a
`GpuNativeDecodedFrameVideoSampling` contract. That sampling contract is the
single place where the renderer learns limited/full range, YCbCr matrix,
transfer characteristic, effective bit depth, and chroma siting. When a
concrete backend reports readiness for that exact `(handle kind, source format,
transfer mode)` route, the plan
allocates a renderer-owned linear `Working` frame handle; the imported decoder
surface remains a backend object consumed by the native sampling/input transform
pass. Aggregate handle and format lists are diagnostic projections only; they
must never be crossed as a Cartesian product. Conflicting duplicate route facts
fail support construction, and a missing exact pair fails admission.
The request-only native estimate charges only the renderer-owned encoded-RGB
and working outputs. The already-created decoder surface is governed by Media
Frame Store residency and is not counted again as a renderer texture; direct
import owns no duplicate YUV bridge allocation. D3D12 descriptor validation
still rejects codec-aligned storage above a 2:1 visible-pixel envelope so a
malformed or unexpectedly padded surface cannot escape bounded admission.
Native YCbCr conversion and OCIO input conversion remain two explicit renderer
passes with one color contract. `GpuNativeYuvDecoder` samples the native luma
and chroma plane views into a renderer-owned `Rgba32Float` source frame whose
descriptor is `Source + EncodedFloat`; this frame is encoded RGB in the resolved
source color space, not linear working data. `RenderGpuInputStageResourcePlan`
then consumes that already GPU-resident frame without an upload and executes the
same OCIO source-to-working processor used by CPU-uploaded source frames into a
renderer-owned `Rgba32Float` working texture. Callers cannot lower working
precision. Native RGBA16F/RGBA32F follows the parallel `GpuNativeRgbDecoder`
Module: the Adapter-provided texture must exactly match the planned wgpu format,
extent, and `TEXTURE_BINDING` usage; bilinear materialization preserves alpha,
negative values, and values above one in RGBA32F before OCIO. No current FFmpeg
platform Adapter advertises that RGB route, so the execution Seam is qualified
but physical decoder support remains fail-closed. The native import plan owns distinct encoded-source and
linear-working handles so a
backend cannot skip, reorder, or mislabel either semantic stage.

Compact CPU YUV and shared direct native materialization fuse these two semantic stages into one
physical draw. The shared YUV reconstruction function returns encoded Float32
RGB directly to the existing OCIO-generated input callable, preserving alpha;
only the Working Float32 texture is allocated. OCIO lowering, processor identity,
LUT/uniform uploads and refresh remain owned by the same color runtime. Its
bounded device-owned pipeline cache keys the fused shader by the complete OCIO
identity and input source, and retires with that runtime. The GLSL frontend's
required dummy entry is removed from validated IR before callable WGSL emission;
no custom transfer function or color-engine fallback is introduced. Windows
D3D12 imports use the same fused callable while retaining their native queue,
fence, and decoder-surface ownership contracts.

The opt-in Linux `compact_uhd_frames_reuse_the_standard_working_set` regression
observes exact UHD frames through the production decoder and Viewer using the
Standard 256 MiB idle grant and unchanged active limits. It checks that texture
allocation misses stop after warmup. The previous two-intermediate CPU YUV path
failed this test: returning two UHD Float32 textures evicted the reusable display
texture, producing one allocation and eviction per subsequent frame. Native
texture eviction blocked the realtime caller. The fused path keeps Working
Float32 plus display Float16 within that same grant, eliminating the unnecessary
encoded-RGB texture rather than enlarging the cache. Active demand charges the
retained plane extent and one Working texture, with the exact physical planar
or interleaved texture count. Allocation stability does not itself qualify
playback deadlines or physical HDR presentation.

The same YUV shader is also the sole materializer for media-owned compact CPU
YUV. This is not native decode or GPU zero-copy: the Renderer uploads retained
CPU planes before recording the YUV pass. Native NV12/P010 binds interleaved
luma/CbCr views; FFmpeg planar 8/10/12-bit 4:2:0, 4:2:2, and 4:4:4 bind
stride-preserving luma/Cb/Cr views
without expanding or converting them into an RGB staging image. The compact
plane textures and their immutable views survive ordinary Viewer candidate
clears. A frame clones the slot-owned views rather than creating native views
again; slot replacement or explicit clear retires the views together with their
textures, so a new generation cannot recover an old view. Each physical slot
also owns one immutable YUV uniform buffer and bind group. Reuse compares the
native decoder's canonical sampling contract and actual bind-group layout;
range, matrix, transfer, bit depth, chroma layout/location, storage/output extent,
layout or plane-generation changes cannot reuse stale bindings. These checks
reuse the native YUV contract rather than maintaining another color key.
The active estimate includes the retained uniform's logical bytes. This removes
per-frame uniform allocation from the CPU-plane route: on Linux a tiny uniform
allocation can block behind the same device's large background upload allocation.
It does not claim that required native allocations are nonblocking.
`persistent_upload_slot_reuses_native_yuv_bindings` verifies physical binding
identity reuse, range invalidation and generation retirement on a real adapter.
A bounded
renderer-owned upload worker copies visible plane rows into reusable mapped,
256-byte-aligned transfer buffers before realtime candidate recording. The
runtime distinguishes bounded ticketless prewarming from complete current
candidate preparation. Window and Headless lookahead use `prewarm_cpu_yuv_upload_horizon`;
this retains four speculative results and cannot replace the current candidate's
protected physical input set. `prepare_cpu_yuv_uploads` consumes a complete
Viewer request and performs the same pure active-resource admission as recording
before protecting or allocating its transfers. The estimate includes each
candidate's exact padded staging extent; the worker reuses only matching buffer
capacities so a larger old allocation cannot escape that charge.

The Adapter borrows CPU-staged frames in the exact next-use order of its existing
transport intent horizon. The upload owner retains only the first four distinct
physical inputs of that projection, without interpreting Timeline coordinates.
Farther CPU-staged frames do not evict nearer mapped preparations. Refreshing the
horizon recycles obsolete completed speculation before replacement admission;
already pending work still occupies its original bounded transport until its
result is consumed. Standalone cold prewarming cannot displace the selected
horizon, and full current candidate admission keeps its independent protection.
An empty horizon retires speculation; generation clear removes the projection.
The native `farther_prewarm_does_not_evict_nearest_staged_input` regression first
reproduced nearest-input eviction on the unranked seam and verifies retention
through the explicit ordered horizon on the same production upload owner.

The worker reads the same generation and retained candidate-input table as the
upload owner before starting each transfer. Within a bounded receive batch from
the existing transport, current inputs precede unstarted speculative inputs;
generation-invalid work is discarded before allocation. Promotion does not
resubmit the input or create another admission queue. Native calls and discarded
payload destruction occur outside the shared interest lock. The worker retains
only this interest table, not the result receiver, so consuming retirement still
closes publication and joins the original worker.
`queued_current_upload_precedes_speculative_uploads` pauses the real worker,
promotes the last queued prewarm and verifies that it completes next before
consuming the worker's shutdown receipt.

Unsubmitted preparations retain their CPU mapping after the worker finishes
copying. Speculative replacement returns that same mapped buffer to the existing
worker pool before scheduling its replacement; no GPU remap or native allocation
is needed for matching capacity. The speculative bound includes pending work as
well as completed results, so a fifth allocation cannot be justified by delaying
result eviction until completion. Current candidate admission may reclaim an
unprotected matching preparation, but never another input of its own admitted
set. The first actual recording consumes the CPU mapping exactly once; only
submitted storage uses the existing completion-bound remap. Generation clear and
consuming retirement retain their original ownership boundaries.
The native `unsubmitted_prewarm_recycles_native_storage_without_growing_capacity`
regression checks both physical buffer identity and changing source bytes across
eight unsubmitted preparations under the unchanged four-entry bound.

The upload owner protects every distinct contributing input of the admitted
candidate and retains its source Arc together with its physical key, including
inputs that have not yet entered the bounded worker transport. Caller release
therefore cannot leave an address-only identity that aliases a later allocation.
Replacement, generation clear and consuming retirement release these references.
The native `admitted_candidate_retains_unscheduled_source_identity` regression
pauses the real worker, drops the caller's inputs and checks both retention and
release through the production owner. This protection is independent of the
unchanged four-entry worker transport. Readiness is read atomically from that owner after the whole set is admitted. Recording
keeps one immutable transfer lease per input until the candidate finishes; a
source reused at multiple materialization extents does not consume or copy its
CPU preparation twice. Successful candidates install one submission-bound remap
and worker-pool return per transfer. Abandoned candidates release their recorded
leases. All scheduling, cancellation, generation clearing and worker retirement
remain inside the existing Viewer runtime; this adds no Timeline or Playback
coordinator. The realtime caller records the existing `copy_buffer_to_texture`
commands in the same command buffer as YUV sampling.
Its encoded source output also uses the product RGBA32F policy; compact 10/12-bit
YUV must not take an otherwise hidden RGBA16F shortcut. The explicit layout contract distinguishes
two-plane from three-plane storage, 4:2:0, 4:2:2, and 4:4:4, and most-significant-bit
P010 from FFmpeg's little-endian, least-significant-bit `YUV422P10LE`. Both layouts produce the same typed
`Source + EncodedFloat` intermediate and therefore share color validation,
OCIO execution, spatial scaling, and Viewer composition semantics.

The opt-in native `five_compact_inputs_can_prepare_and_record_one_candidate`
regression first reproduced starvation for five small inputs that passed the
Standard grant. It now covers complete recording despite competing speculative
prewarm. `shared_compact_input_can_materialize_two_extents` covers one input's
multiple uses in that same candidate. Both consume the production retirement
owner before reporting the result; they do not turn missing GPU execution into
qualification evidence.

The YUV shader uses unfiltered `textureLoad` operations because YUV plane
formats are not assumed filterable. It performs renderer-defined bilinear
4:2:0, 4:2:2, or 4:4:4 chroma reconstruction using explicit Left, Center, or TopLeft sample origins,
expands full or limited range in coded-value space, and applies BT.709 or
BT.2020 non-constant-luminance matrix coefficients. The same code path derives
8/10/12/16-bit scaling and most/least-significant-bit alignment from the physical
descriptor. P010/P012 MSB-aligned samples are converted from normalized 16-bit
storage back to their exact code range; treating `R16Unorm` directly as normalized
10/12-bit data is invalid.
RGB values are not clipped before OCIO, preserving undershoot, overshoot, and
HDR signal precision. A small integration target executes P012 4:2:0, P212
4:2:2, P416 4:4:4, and RGBA32F on real wgpu, covers shader compilation, plane
bindings, range expansion, neutral chroma, exact texture validation, alpha, and
extended-range RGBA32F readback without linking the renderer's giant unit target.
The contract carries the complete `RenderInputTransform`, not only the target
working color space. OCIO engine selection, tone-map policy, working space, and
the required GPU backend therefore remain explicit through import planning.
Native import rejects CPU OCIO backends so platform adapters cannot substitute
an independent source-to-working transform.
Every YCbCr format must validate its descriptor bit depth and subsampling;
P012/P016, P210/P212/P216, P410/P412/P416, Y210/Y212, and XV30/XV36 are distinct
identities and must not be reinterpreted as P010. RGB/BGRA/float native surfaces
must validate with an RGB matrix. Subsampled YCbCr fails closed when chroma
siting is unspecified; 4:4:4 permits `Unspecified` because it has no subsampled
grid whose origin needs interpretation. Matrix and transfer remain mandatory.
The sampling matrix and transfer must also exactly match the resolved source
color space encoding; conflicting source labels and sampling facts are rejected
before backend execution or GPU frame allocation.

The default support contract is fail-closed. A platform without a complete
native-surface sampling and OCIO input backend must use
`GpuNativeDecodedFrameImportSupport::unavailable()` and planning must return
`RendererBackendUnavailable`. Windows DX12 is the first concrete backend: it
advertises `D3D12Resource` plus only the NV12/P010 formats enabled on the actual
wgpu device. A decoder reporting a GPU handle kind, or an OS name implying a
potentially importable family, is not enough by itself to claim hardware decode
playback, zero-copy, or low-copy frame residency. Diagnostics report the
specific missing layer: decoder GPU handle absent, renderer backend not ready,
unsupported handle kind, or unsupported source format.
The Windows D3D12VA Adapter remains intentionally NV12/P010-only because the
linked FFmpeg D3D12 frames contract exposes only those formats. Metal adds
P210/P216 and P410/P416 plane views when 16-bit normalized texture support is
enabled. The Linux Vulkan DRM-PRIME Adapter adds P012 under the same
feature condition. Packed Y210/Y212/XV30/XV36, P212/P216/P410/P412/P416 on
unimplemented backends, and renderer-native RGB float remain explicit blockers;
being modeled in the shared descriptor is not execution support. Legacy DXVA2 and VDPAU can be FFmpeg CPU-transfer fallbacks, but they must not
be presented as the modern GPU-native renderer import path.

The app layer owns the combined readiness report because it is the first layer
that can see media decode facts and device-scoped renderer backend support
together. UI-independent `app::native_video_import` evaluates those facts into
one playback admission and one stable readiness report; Window and Headless
Adapters only project the result into their telemetry. This avoids giving media
a renderer dependency or making a Widget module the owner of execution
admission. CPU-decoded frames remain `CpuDecodedMedia`. Every ready support
contract declares `GpuNativeDecodedFrameImportMode`: D3D12VA, Metal, and Vulkan
direct-texture backends report `ZeroCopy`. A future Adapter that requires one
GPU pixel copy must explicitly report `GpuBridgeCopy`/`ReadyLowCopy`; the
production Windows path does not. A missing mode fails closed; backend construction or a native
handle alone can never imply zero-copy. D3D11VA remains a media
hardware-decode CPU-transfer
fallback; the renderer does not advertise the rejected D3D11-to-D3D12
cross-API sharing experiment.

For D3D12VA HEVC, each interactive or exact-seek codec decodes with one
FFmpeg thread. Superseding a seek while demux was active reproducibly
removed the renderer device on an RTX 3050 Laptop during Main10 recovery.
The worker pool, hardware surface import and continuous playback pipeline
keep their normal concurrency. Verify both cancellation recovery and
continuous playback with the original Main10 gates.

A renderer-qualified Windows device root retains the physical DXGI vendor and
device identity. A narrowly qualified driver/stream incompatibility may require
a software codec open to read SPS-derived coded geometry before attaching a
hardware decoder to that device. A preferred hardware request then reports
`DeviceStreamCapabilityRejected` and falls back to software; a required
GPU-resident request fails closed with the same device, codec, profile, and
coded-extent evidence. The policy must name an observed physical adapter and
must leave other adapters and qualified extents on D3D12VA. Runtime decode is
never used as a probe when failure can remove the renderer-owned device.
There is deliberately no independent platform graphics-device probe. Such a
probe can select a different physical adapter and cannot prove feature,
allocation, queue, or synchronization compatibility with the active Renderer
device. The concrete import runtime created from that active Adapter/Device/Queue
is the sole capability authority. Any copy step must be reported from actual
execution evidence rather than a preflight label.
Media may report a platform-preferred hardware decode candidate such as
D3D12VA, D3D11VA, VideoToolbox, VA-API, or CUDA/NVDEC plus its backend-specific surface
formats, but a candidate is not renderer readiness. Windows candidates must be
ordered D3D12VA, D3D11VA, then legacy DXVA2; Linux candidates must be ordered
VA-API, CUDA/NVDEC, then legacy VDPAU. Runtime FFmpeg/codec/device failure may fall through
to the next backend. Windows support becomes ready only after
`D3D12NativeVideoImportBackend` binds the active adapter/device/queue and
publishes its renderer-qualified FFmpeg device root. Linux Vulkan support is
ready only after the active non-NVIDIA renderer exposes and matches its DRM
render node for VA-API DMA-BUF import, or the active NVIDIA renderer UUID
matches a CUDA ordinal with external-memory and semaphore support. Missing
device identity or native interop remains unavailable.

Linux direct-import CPU attribution records physical-handle validation,
synchronization, adoption, and any CUDA device-to-device plane copy in
`bridge_acquire_us`. Shared plan/source validation completed before entry into
the platform backend is not relabeled as bridge-free work. The manual production
latency diagnostic separates the first preroll candidate from warm frames,
waits for GPU completion and native-owner release, and can enforce an explicit
p95 deadline. Generated fixtures establish only local software execution.
Renderer and product-window device creation request the adapter-supported subset
of wgpu `TEXTURE_FORMAT_NV12` and `TEXTURE_FORMAT_P010` through the shared
`native_video_texture_device_features` contract. P010 is admitted only when
`TEXTURE_FORMAT_16BIT_NORM` is also available and enabled because its luma and
chroma plane views are `R16Unorm` and `Rg16Unorm`. Enabling those features is
only a texture-format prerequisite: it does not prove that a decoder resource can be
shared, synchronized, adopted by the active wgpu device, sampled, or transformed.
Readiness therefore remains fail-closed until backend construction validates
the complete platform import path. Diagnostics distinguish missing device
format features, non-DX12 adapters, and backend construction failures.
Adapter selection enumerates the backends enabled on the wgpu instance. On
Windows it prefers a DX12 adapter exposing native NV12/P010 formats, so the
D3D12VA direct path is not accidentally disabled by selecting a Vulkan
representation of the same GPU. An explicit `WGPU_BACKEND` restriction remains
authoritative because excluded backends are absent from instance enumeration;
if enumeration yields no usable adapter, selection falls back to wgpu's normal
request path.
The Windows renderer backend owns D3D12VA source admission. Before any resource
sharing, it verifies FFmpeg's retained `AVD3D12VAFrame` ABI, the actual D3D12
NV12/P010 resource descriptor, visible-versus-storage extent, single-resource,
single-mip/sample layout, decode-fence device ownership, and exact adapter LUID
equality with the active wgpu DX12 adapter.
Codec-aligned storage dimensions may exceed the visible frame; smaller storage
is invalid. App, Core, and generic Platform code must not duplicate or weaken
these Renderer resource invariants.
Backend construction resolves the active DX12 adapter LUID to the DXGI index
used as typed admission identity, then constructs an FFmpeg D3D12VA device root
over the exact wgpu `ID3D12Device`. App installs that root into the worker-family
pool before it publishes native-decode admission. The pool replacement is
generation-safe: active FFmpeg `AVBufferRef` leases remain valid, but old
Sessions fail current-generation compatibility and App cancels old Broker
bindings plus decoder-resource cache residency. A late old-device result is
therefore stale rather than cache-only.

Every admitted D3D12 surface must report the same raw device pointer and adapter
LUID as the Renderer. The single Renderer queue waits on FFmpeg's per-frame
decode fence without a CPU wait, records `COMMON -> WGPU shader resource`,
adopts the original multi-plane `ID3D12Resource` into wgpu, runs YUV sampling
and OCIO, then records `WGPU shader resource -> COMMON`. It signals one strictly
monotonic renderer-completion fence after the release transition. The Media
frame lease and both transition command allocators/lists remain retained until
a nonblocking fence query proves the final renderer read. There is no shared
handle, renderer-created YUV texture, NT handle, decoder-device queue, or pixel
copy in this path.

At most four source leases may be in renderer flight. Exhaustion returns typed
`GpuNativeDecodedFrameImportError::Backpressure`; presentation keeps the last
completed output and may retry or discard the obsolete candidate without a
surprise CPU transfer. If queue execution or completion signaling becomes
ambiguous, the source and command objects are poisoned and retained for the
backend lifetime rather than being released unsafely. A device-removed
completion-fence sentinel remains a typed physical terminal. Compatibility
diagnostics retain the old `(contract pools, bridge entries)` schema, but the
Windows implementation reports `(1, 0)`; retained-source count is the actual
in-flight lifetime evidence.

Metal and Vulkan use the same shared direct-plane Module. Their platform
Adapters wrap CVPixelBuffer/IOSurface or DMA-BUF planes, while the shared Module
retains the complete Media frame handle through `on_submitted_work_done`; wgpu
texture drop alone is not treated as proof of the final GPU read.
The Metal Adapter matches exact CoreVideo pixel-format constants through
Rust-style uppercase import aliases; the native numeric values are unchanged.

Production-path real-media gates must prove native D3D12VA/P010 residency,
zero bridge-copy/readback/upload counts, native import execution, GPU timestamp
coverage, bounded retained-source reuse, and final zero retained sources. The
device-root integration gate separately proves real DX12 runtime construction,
FFmpeg adoption, idempotent install, replacement generation, `ZeroCopy`, and
zero bridge residency; it does not substitute for the real-media cadence gate.

Native-import GPU attribution is independent from the semantically fixed
Viewer suffix timer because native import submits its YUV/input-color prefix
before the caller-owned Viewer command buffer. Timestamp capability and
activation are separate: the default
`NativeVideoImportGpuTimingPolicy::Disabled` allocates nothing even on a
capable device; an evidence owner must explicitly select `Enabled { capacity }`
within the hard `1..=256` slot range. An activated D3D12 backend owns that
bounded asynchronous ring with exactly three ordered points:
post-acquire/start, after YUV-to-encoded-RGB, and after the source-to-working
input color stage. Every completed sample carries both a backend-runtime-local
Viewer-candidate token and import token, plus an optional lock-free observation
of whether the decoder fence was already complete before the queue
wait/copy/acquire chain. A report spanning multiple renderer runtimes must add
its own execution-session identity instead of treating either token as
process-global. The two reported deltas are
`yuv_decode_marker_bracket_us` and
`input_color_marker_bracket_us`; they must never be inferred from CPU recording
time or the later Viewer suffix.
Because the start counter is written in the wgpu import command buffer, these
deltas intentionally exclude decoder execution, decode-fence wait latency, and
the raw acquire transition that orders that command
buffer. Each bracket can still contain implicit barriers, scheduler gaps, and
backend command placement/reordering within its marker boundaries; neither
field claims pure shader time. The optional fence-ready fact helps classify
upstream readiness but is not a duration measurement.
The execution owner polls the device for its own lifecycle reasons;
`ViewerGpuExecutionRuntime` only exposes a collect-after-device-poll seam that
performs `try_recv`/mapped-readback work and never initiates polling. Cumulative
diagnostics separate `capability_supported`, `activated`, and
`inactive_reason`, then report `samples`/`pending`/`missing`/`dropped`. Those
accounting categories are disjoint and sum to valid-output imports.
Here `submitted_imports` means imports that returned a valid renderer working
frame. A native-import failure after ambiguous queue acceptance is excluded even
though the GPU may have accepted its command buffer; timing diagnostics are
usable-output coverage, not an inventory of all possible GPU work.
Ring exhaustion drops only telemetry, and disabled policy, unsupported
timestamp features, or a readback/runtime failure leave timing inactive without
failing, waiting, spinning, or changing the rendered frame. Ambiguous failure
after queue submission disables and retires the whole timing lifecycle instead
of recycling possibly in-flight query resources.
Viewer recording captures its candidate token locally at entry, carries that
exact value through every import, and ends the candidate scope on every ordinary
`Ok`/`Err` return. When timing is active, a successful
`ViewerGpuExecutionRecord` owns one move-only
`NativeVideoImportCandidateTimingReceipt`; the presentation Adapter may move it
out exactly once with `take_native_video_import_timing_receipt`. Its
`submitted_imports` is produced only by terminal probe consumption inside that
exact candidate scope and satisfies
`submitted_imports = scheduled_samples + missing_samples + dropped_samples`.
`scheduled_samples` means asynchronous readback was successfully registered,
not that a hardware sample has completed. A successful active candidate with no
native imports therefore returns an explicit all-zero receipt. Disabled or
unsupported timing returns no receipt, and a failed Viewer record suppresses
its receipt even if an earlier import already scheduled a sample.

A completed sample from such a failed candidate retains its original token and
remains deliberately unmatched, so report validation can classify it instead
of attaching it to a later frame. An internal renderer panic is not converted
into recoverable timing evidence; the outer panic-isolation seam must drop and
rebuild that renderer runtime. If a caller nevertheless starts another
candidate while a prior scope remains active, timing fails closed and disables
itself rather than rebinding later imports to the new token.

The media layer's FFmpeg hardware codec config probe is also only planning
evidence. It can prove that the linked FFmpeg decoder advertises a backend
config for H.264/HEVC/etc., but it does not create an OS device, expose a
native surface handle, or satisfy renderer import support by itself.
The cached FFmpeg hardware device-context probe goes one step deeper by creating
and releasing an `AVHWDeviceContext`, but it is still not a decoded-frame
residency contract. Renderer readiness requires an actual decoded surface handle
plus one exact renderer-qualified handle/format route that can sample that
surface; a descriptor-supported high-bit format alone proves no route.
`HardwareDecodeCpuTransfer` is also not renderer readiness: it proves FFmpeg
hardware decode can be configured and hardware frames can be transferred back to
CPU RGBA, but the compositor still receives CPU-uploaded RGBA rather than a
native decoder surface.

Viewer GPU output telemetry now preserves decoder residency and payload
sampling facts through both renderer-owned source contracts. `ViewerGpuMediaSource`
carries CPU RGBA source pixels plus decoder diagnostics for the GPU OCIO upload
path; `ViewerGpuNativeSource` carries a native decoder surface contract
without CPU pixels. It also carries the exact aspect-fitted materialization
extent resolved from the Preview request, distinct from the physical native
surface extent. It retains the complete media-owned
`PreviewNativeDecodedFrame`, including the opaque process-local handle token,
instead of flattening the payload into diagnostic facts; this preserves the
resource identity and lifetime required by the renderer import backend. Both
preview source contracts expose `DecodedGpuFrameHandleKind`,
`DecodedVideoSurfaceFormat`, and `DecodedVideoSampling` (range, chroma location,
and effective bit depth) when the decoder reported them. The window layer maps
GPU-resident YCbCr/RGBA facts into `GpuNativeDecodedFrameTextureFormat` and
combines decoder sampling with the resolved source color space into
`GpuNativeDecodedFrameVideoSampling` only at the app readiness seam. Unknown
range, unsupported chroma siting, bit depth mismatches, or RGB surfaces whose
resolved source color space does not have an RGB matrix fail closed before
readiness can report its declared transfer mode. Frame residency diagnostics can therefore
distinguish CPU-decoded media, native GPU-decoded media, native media blocked
by missing sampling facts, mixed CPU/native stacks, and procedural GPU-native
content across the concrete D3D12, VideoToolbox/Metal, and VA-API/Vulkan
Adapters.
The renderer owns `NativeVideoImportRuntime` independently from the
swapchain UI renderer. On Windows it constructs the concrete renderer
backend from the active adapter/device/queue and publishes that backend's support
contract; construction failure remains unavailable with its exact reason. The
runtime survives surface-format/UI-renderer rebuilds so display changes do not
discard the device-bound import runtime. A Renderer device rebuild publishes a
new decoder-device generation and retires old native decode/cache authority. It
allocates native import frame ids from the same
`RenderGpuOutputBoundaryRuntime` namespace that will receive the returned
working resources, preventing resource-table id collisions.
Renderer readiness must remain in
`PreviewHardwareDecodeAdmissionDiagnostics`. It must not be copied into
media `HwAccelProbe`, `PreviewDecodeDiagnostics`, hardware-decode decisions, or
media blocker enums. Media reports whether decode produced a retained native
surface; the app separately reports whether the active Renderer capability
allowed requesting that surface. Only the app admission boundary combines
those facts.
Concrete import execution belongs behind
`GpuNativeDecodedFrameImportBackend`. The shared
`PreviewNativeDecodedFrame` payload implements the renderer-owned
`GpuNativeDecodedFrameImportSource` contract directly. Conversion from
`DecodedVideoSurfaceFormat` to `GpuNativeDecodedFrameTextureFormat` is also
renderer-owned and returns `GpuNativeDecodedFrameSourceFormatError` for
non-native media formats. App code may consume that conversion for readiness
diagnostics, but it must not maintain a parallel renderer-format mapping.
The media payload's `PreviewNativeDecodedFrameHandle` retains an opaque
backend-owned resource lease. A matching import backend may downcast that lease
to its concrete resource type while the frame is borrowed; app/platform
schedulers may inspect kind/id diagnostics but must not reinterpret them as OS
handles. This keeps native resource release tied to the last frame/handle clone
instead of cache or window timing.
The first production media lease is `FfmpegNativeDecodedFrameResource` for
FFmpeg's D3D12VA ABI. It retains the source `AVFrame`/`AVBufferRef` and exposes
the borrowed `ID3D12Resource`, decode fence, and fence value only to the
matching renderer import backend. Media returns this payload as
`InProcessFfmpegNative` after app admission; renderer support becomes ready only
after `D3D12NativeVideoImportBackend` validates and imports that exact lease
into the planned float working-space resource. Media also understands FFmpeg's
preferred D3D11 frame ABI for ownership and CPU-transfer fallback diagnostics,
but no D3D11 native renderer backend is advertised.
The shared
`execute_native_decoded_frame_import(...)` helper owns support validation,
working-frame plan creation, backend invocation, and returned-resource contract
verification. Platform/window/app code must not fabricate
`GpuColorFrameResource` entries directly from decoder handles; a real D3D12,
D3D11, VideoToolbox, VA-API, or CUDA adapter must return the exact planned float
working frame or fail with a structured backend error.
Native NV12/P010 sampling carries the decoder matrix independently from the
encoded RGB source color-space identity. The GPU YCbCr pass supports BT.709,
FCC, BT.470BG/625-line BT.601, SMPTE 170M/525-line BT.601, SMPTE 240M, and
BT.2020 non-constant-luminance coefficients. Matrix identity is never rebuilt
from RGB primaries; explicit unsupported matrices must be rejected before GPU
resource import.

## Effect Integration

The compositor chooses a plain, grade-only or full point program from the operation
slice at draw time. They share the same binding layout, source projection,
mask logic, blend arithmetic and fragment entry points. The plain variant
uses an identity function in place of the point interpreter. Short grades share
their operation implementations with the full interpreter. Each program
compiles only the blend targets the device uses. Exact adjustment Mix remains
an independent pass.

The fused compositor classifies every point operation in
`gpu_compositor/point_coverage.rs`. A stage that reads uncovered RGB or writes
coverage must run on transparent input. A separate proof determines whether a
fully opaque input remains opaque. The host packs one visit bit per operation
in the point pass control word. The shader tests the **current** alpha before
each step because an earlier operation can remove or restore coverage.
Procedural solids use the same test during culling. Only samples inside the
transformed source enter its graph. A generator cannot paint the unused corners
of a projected bounding rectangle.

The spatial driver owns a bounded pipeline table per device instance.
`spatial_pass_gpu/pipelines.rs` binds a typed kernel to its shader module,
binding layout and fragment entry. The first draw initializes each dependency
once, and later draws can share it without a string lookup. Point-only frames
allocate no spatial shader modules or render pipelines. These slots are local
implementation details. Graph identity, pass order, scratch grants and frame
lifetimes stay with their existing owners. Validate new recipes through shader
assembly, device pipeline creation and a pixel comparison with the scalar path.

`mondrian-effects` lowers supported compiled graphs to `CompiledEffectGpuPlan`,
a graphics-API-neutral contract. The preview scheduler carries that plan and
the timeline frame seed across the app/window boundary; it does not interpret
effect math or own wgpu resources. `GpuFrameCompositor` consumes the plan in its
`Rgba32Float` working-space pass. Media and solid plans apply before
straight-alpha source composition. Adjustment plans apply to the lower
accumulator and retain the Core `EffectPassBlendPolicy`: default Normal mixes
original and processed associated scene-linear RGB and coverage by opacity.
The Mix pass loads the two actual corresponding texels without re-filtering.
It evaluates the finite Float32 dyadic polynomial with fixed integer storage,
then rounds alpha and the exact straight-RGB quotient once, ties to even. Each
term has at most three factors; 19 fixed 32-bit words cover its full exponent
span and quotient alignment. The same arithmetic uses four active words when
the admitted significand span fits 128 bits. Endpoint and numerically identical-texel
branches retain the exact selected input, including hidden RGB and signed zero.
The identity comparison maps only zero bit patterns to comparison zero; tiny
nonzero values retain their identity without a floating comparison. Mutable host
input and completed readback still use the sole typed frame validator. Invalid
intermediate texels stay invalid for completed-frame admission; this arithmetic
does not turn a nonfinite signal or invalid coverage into a finite output.

This kernel consumes only the compositor's admitted StraightCoverage/Opaque
frontier. Unrestricted Float association still requires a different admitted
consumer; neither a coverage clamp nor an implicit conversion expands this
route. Fixed shader-local storage has no host allocation, extra raster, queue
or DSP replay. Shader compilation, actual adapter arithmetic, register/spill
pressure and full Preview/Export performance are separate qualifications; a
bounded exact model or a small correctness image is not a realtime receipt.

Explicit Blend retains the selected compositing law. Mix can lower coverage, so
Opaque output admission is proved in layer order rather than from any earlier
Opaque source. The retired RGBA8 global
executor/upload/readback path must not be reintroduced.
Media affine transforms (translate, scale, rotate, and non-singular shear) are
inverse-sampled in that same GPU pass for both uploaded and native-decoder GPU
working frames, so ordinary clip transforms do not introduce a readback.

Typed two-input visual Transitions are not decomposed into ordinary GPU layers.
`ViewerGpuExecutionLayer::CrossDissolve` owns two
`ViewerGpuTransitionInput` branches, and every non-transparent branch reuses
the same `ViewerGpuSourceLayer` preparation contract as an ordinary Timeline
source. The complete two-branch payload has one boxed owner so the ordinary
Source/Adjustment enum variants do not inherit both endpoints' inline size;
this indirection changes storage only, not endpoint identity or execution.
Each branch therefore completes source color conversion, affine
transform, Clip opacity and effect-domain processing before a dedicated
working-linear pass interpolates premultiplied coverage and restores the public
straight-alpha contract. Transparent endpoints reduce to one correctly
weighted source without inventing pixels. Preview execution records a distinct
`gpu_cross_dissolve_passes` fact, while a real-wgpu readback test compares the
shader with the Export/CPU reference formula. An ordinary source-over opacity
pair remains an invalid lowering.

The native point subset is a bounded single-source chain of ColorAdjust,
creative LUT, White Balance, Primaries, ASC CDL, RGB/YRGB and secondary Color
Curves, Vignette, deterministic Grain, and Crop. Effects compiles white balance into a working-space Bradford matrix
and supplies already validated Primaries/CDL vectors; the renderer only lowers
those immutable values into the common point uniform and WGSL. One pass accepts
at most sixteen operations, remains far below the 64 KiB uniform limit, and
splits longer admitted tails through the heterogeneous execution plan.
Unsupported topology, neighborhood spatial sampling, and custom operations
remain explicit lowering blockers until dedicated renderer graph passes provide
their resource and alpha contracts.

Qualifier is a dedicated non-preserving-domain GPU graph path. It is not
inserted into the point-operation uniform: the heterogeneous suffix lowers the
Effects-owned `PreparedQualifier` as `SceneLinearRgb -> AlphaMask`, then records
the existing GPU Mask pass or a dedicated Matte Preview pass. HSL and 3D
Include/Exclude sampling, Clean Black/White, inversion, box denoise, and
Gaussian feather mirror the CPU Float32 algorithm. The qualifier owns exactly
one pass without refinement, two passes with one separable refinement, or four
passes with both; every output/private RGBA32F texture is retained through the
submission and enters physical byte/texture admission. A real-wgpu parity gate
covers HSL, 3D, negative/HDR input, refinement, Mask output, and opaque
grayscale preview at `1e-4` maximum per-channel error, and proves the runtime
materialization table is empty afterward.

Power Window is a separate grade-matte GPU graph path. `MaskSource` geometry is
rasterized once in the cancellable CPU Float32 prefix and uploaded as
`AlphaMask + NonColorData`; `MaskCombine` reduces multiple Window textures with
Add, Subtract, Intersect, or Difference, and `MatteMix` combines an ungraded
base with its graded branch. The dedicated WGSL pass writes
`mix(base.rgb, graded.rgb, matte.a)` and copies `base.a`, so it cannot turn a
Window into programme transparency. The plan, token/live-set validator,
physical texture/byte admission, and runtime materialization table cover both
passes. A real-wgpu parity gate exercises the complete route, HDR/negative RGB,
and alpha preservation against the CPU Float32 reference at `1e-4` maximum
per-channel error.

Compiled curves do not consume per-operation uniform capacity beyond their
small location/mode/luminance descriptor. The compositor's device-resident
RGBA32F grade-resource atlas packs each curve set as a `256 x 3 x 1` slab beside
creative LUT cubes and keys residency by complete semantic fingerprint. WGSL
uses explicit texel loads and linear interpolation, including endpoint-slope
HDR extrapolation. A neutral-secondary flag bypasses the HSV stage exactly.
The real-wgpu point-chain parity test includes non-neutral Hue/Luma/Saturation
curves plus negative and greater-than-one values under the same `3e-5` Float32
channel budget.

Non-scene-linear point plans carry their exact `EffectColorDomain` into the
renderer. `RenderEffectColorDomainGpuPlanner` resolves that declaration into a
paired stock-OCIO identity route (`Working -> Effect -> Working`) using the
project color engine. `ColorFrameDomain::Effect` and
`RenderGpuColorTransformResourcePlan` describe the GPU-resident floating-point
intermediate and allocate it from the shared texture pool without upload or
readback nodes. `RenderGpuOutputBoundaryRuntime` records the two prepared OCIO
passes and a standalone `GpuFrameCompositor::record_point_effect_pass` into the
same caller encoder. The point pass retains the `Effect` descriptor, preserves
alpha, performs no blend, and returns a GPU working frame only after the second
stock-OCIO pass. Scene-linear effects omit this route entirely; data and alpha
domains remain non-convertible. The ordinary working compositor still rejects
an unmaterialized external-domain plan rather than evaluating encoded/log math
on working-linear samples.
App preview diagnostics count internal transforms separately from source input
and display/output transforms, preserving per-pass call and pixel evidence
without misclassifying them as transfer boundaries.

A real-wgpu readback test compares the fused media and adjustment outputs
against `apply_compiled_effect_graph_rgba_f32(...)` and
`apply_compiled_effect_graph_pass_rgba_f32(...)` per channel. This is the
numerical contract for extending the GPU subset; shader parsing or successful
command recording alone is not sufficient evidence of effect correctness. The
qualified chain includes working-space White Balance, Primaries, and no-clamp
ASC CDL and holds the same `3e-5` maximum per-channel Float32 budget while
retaining extended values.
An additional real-wgpu round-trip test compares
`Working -> OCIO -> display-encoded point effect -> OCIO -> Working` against the
stock-OCIO CPU processor with a `3e-5` maximum channel budget and asserts zero
upload/readback nodes around the effect route.

## Viewer Working-Linear Spatial Processing

`viewer_execution.rs` is the renderer-neutral entry boundary for Viewer GPU
inputs. `ViewerGpuExecutionLayer`, `ViewerGpuSourceLayer`,
`ViewerGpuTransitionInput`, `ViewerGpuMediaSource`, and
`ViewerGpuNativeSource` contain only media payloads, color transforms, effect
plans, typed graph relationships, compositing parameters, and native-resource lifetime. They contain no
Window registration key, playback ticket, cache key, or headless completion
policy. App code consumes these contracts directly; it must not re-export them
under App-owned aliases.

Native decoded-frame format and sampling resolution is Renderer policy and
therefore lives beside `NativeVideoImportRuntime`. Unknown range,
bit-depth mismatch, unsupported chroma location, or an RGB/YUV matrix mismatch
fails closed before backend execution. Product admission explanations remain an
App Adapter responsibility: they may combine exact media facts with the
device-scoped Renderer support snapshot, but cannot reproduce import format
policy, probe another graphics device, or construct Renderer resources.

`viewer_runtime.rs` owns the complete device-scoped Viewer execution lifetime.
Its immutable `ViewerGpuExecutionRequest` is independent of Window widgets,
texture registries, playback tickets, cache identities, and headless gate
policy. One `record` call executes native/CPU input preparation, working-linear
effects and compositing, Viewer crop/resize, the display boundary, and optional
proven calibration; `ViewerGpuExecutionRecord` returns the retained output plus
stage, compositor, spatial, residency, and fallback evidence. Window and
headless Adapters resolve the texture view from this same runtime, then perform
their distinct registration or completion obligations themselves. The
headless Implementation lives in the UI-independent App layer, uses a
full-frame spatial contract, and imports no Widget or Window publication type.
The Adapter also supplies a typed `ViewerGpuOutputPrecision`: SDR without
calibration may use the lower-bandwidth `Encoded8` carrier, while HLG, PQ,
high-bit validation, and any display-calibration route use `EncodedFloat16`.
The renderer no longer guesses output precision from calibration presence, and
rejects a calibration request paired with an 8-bit carrier before recording
frame commands. This prevents an HDR View from being silently quantized before
the presentation boundary without forcing every ordinary SDR frame through a
half-float target.
When recording fails, the Window Adapter may unwrap a composite-graph error only
to preserve the renderer's typed first-blocker telemetry; it must not reproduce
graph scheduling or collapse effect-domain failures into a generic CPU fallback.

### Window drawable acquisition

The Window Adapter owns a capacity-one native surface acquisition worker.
Window/Surface creation and the initial configuration stay on the event-loop
thread. The worker retains the actual surface and calls `get_current_texture`
without holding its short handoff lock. Subsequent configuration revisions are
coalesced and applied on the event-loop thread, serialized with the Window's
queue submissions, after the worker has released any obsolete drawable.
Background configure must not race a Viewer submission: wgpu's device-idle
wait can fail and terminate the Viewer GPU generation. Native drawable waits
cannot suspend the event-loop's
existing Playback clock, producer/result, or GPU-completion observation.
It owns no Timeline, picture, color, Frame Demand, or presentation authority.

Periodic macOS display observation waits for this same acquisition owner to
return before querying Metal surface capabilities. Those queries share the
native surface lock with drawable acquisition. While acquisition is pending,
its existing completion event supplies the observation wake; an already-due
display poll must not spin or block Playback on that lock. The original display
observation remains due and runs when acquisition returns.

A drawable is transferred only for the latest configuration. A move-only paint
guard excludes configure and another acquisition until recording/present (or
unwind) returns and the real texture is released. Revoking a ready drawable also
holds that exclusion through its destructor; notification order alone cannot
protect against a spurious wake. UI commands and texture registrations are
resolved at consumption, not captured as an unbounded queue of old pictures.
The shared UI renderer still records the same carrier, text, color, MSAA and
present path. Surface availability events carry the Window generation and are
wake hints only; retired-generation hints have no publication authority.

Replacing a Window closes the old acquisition admission and retains its owner
while the existing GPU generation is handed off. Finished acquisition workers
are consumed without waiting on the realtime event-loop; final shutdown uses
the same original caller deadline for every remaining surface and GPU owner.
The strict Window closure inventory includes active and retired surface worker
receipts. The device/surface reopen receipt requires the painted old active
surface worker to have actually terminated. A blocked worker, failed wake,
panic, missing field or duplicate/mismatched generation cannot qualify as
released. Fallback Drop closes admission but never asserts successful closure.
No new Clock, quality policy, native renderer or CPU fallback is introduced.

GPU-resident media layers with log or display-encoded effect domains are
preprocessed through the runtime-owned `OCIO -> point effect -> OCIO` route
before working-linear affine/compositing. Procedural solids with those external
effect domains first materialize their unblended, untransformed, full-precision
color into a pooled working GPU frame, then use that same route; layer opacity,
affine transform, and blending remain after the effect-domain round trip in
authored order. The consumed plan
is removed from the working compositor request, so an otherwise eligible
opaque single layer can retain its passthrough path. Straight-coverage layers
still composite over transparent black: forwarding their working texture would
leak hidden RGB where alpha is zero. CPU working-frame fallbacks use an
explicit pooled RGBA32F upload node before the same effect-domain route; this
reports exactly one upload stage and no readback, while GPU/native media retain
their transfer-free path. The upload plan retains the CPU frame's shared
immutable RGBA32F payload instead of repacking another full-frame host buffer.
Scene-linear solids retain the direct procedural-uniform fast path for every
invertible affine transform. The composite shader applies inverse-affine source
bounds and evaluates fused position-dependent effects in source coordinates,
so transformed solids need neither a full-frame materialization pass nor a
second RGBA32F texture. Singular transforms remain typed blockers.
External-domain adjustments are scheduled by the renderer-owned composite graph:
it finalizes the lower accumulator, executes the stock-OCIO round trip, blends
the processed frame back with the authored typed Adjustment pass policy, and
continues upper layers from that working accumulator. Contiguous ordinary layers
remain batched rather than forcing one compositor submission per layer. The
adjustment merge is a dedicated single-pass node that samples the original
accumulator directly; it does not build a two-layer composite or allocate/copy
an extra accumulator first.

Layers whose clamped opacity is exactly zero are non-contributing graph nodes.
The Viewer removes them before native import, CPU upload, source color
conversion, procedural materialization, or effect-domain preparation. The
shared composite graph also ignores zero-opacity external adjustments, and the
low-level compositor excludes all zero-contribution layers from capability
validation, passthrough selection, and pass recording. Diagnostics therefore
describe only executed work, and a visible GPU layer beneath an invisible
adjustment retains a zero-pass GPU passthrough when the visible layer is opaque.

`GpuCompositorTextureBindingDiagnostics` separately counts texture bind-group
creation and cache hits. This keeps backend object churn observable without
conflating it with uniform-buffer writes or render-pass counts.
The compositor uses separate sampled-layer and accumulator layouts so each
binding depends on one texture rather than a per-pass texture pair. Every
pooled `GpuColorFrameWgpuResource` carries a bounded eight-entry LRU of bindings
keyed by compositor/layout identity; the cache therefore survives exact-contract
pool reuse but is dropped with the texture when the pool evicts it. Procedural
dummy bindings are constructed once with the compositor. Hot-frame recording
clones lightweight wgpu handles and never extends a global cache that could keep
otherwise-evicted textures alive.

Every layout identity stored in that resource-owned LRU is allocated from one
renderer-global, strongly typed key namespace. OCIO wrappers, the working
compositor, spatial processing, and future consumers must not maintain separate
numeric counters: equal integers from different subsystems can otherwise return
a cached bind group created for an incompatible `BindGroupLayout` after pooled
texture reuse. The key identifies the concrete layout lifetime, not a frame,
texture, pass, or subsystem-local ordinal.

OCIO fullscreen wrapper inputs use the same resource-owned cache rather than
creating a texture/sampler bind group for every color stage on every frame.
Each prepared wrapper layout receives a device-runtime identity key; its
creation/hit counters are aggregated into
`OcioGpuWgpuBackendObjectRuntimeDiagnostics::wrapper_input_bindings`. Because
the cached binding lives on `GpuColorFrameWgpuResource`, an exact-contract pool
hit remains warm even though the new frame handle has a different ID, while a
pool eviction drops both texture and binding together.

GPU shader extraction keys include the exact `ColorEngine`, endpoints/view,
language, extracted processor cache ID, and the core OCIO cache-revision field.
Immutable Mondrian/ACES packages and validated Custom engines currently use
revision zero because their complete package/config/resource/processor digests
are already part of `ColorEngine`; changed Custom bytes produce a different
engine key. The process-global OCIO selection generation is operational reload
evidence and never participates in shader-cache equality, matching the CPU
Processor Session contract.

`viewer_spatial.rs` owns Viewer-only crop and resize processing. Its typed plan
accepts and produces only GPU-resident `Working + LinearFloat + Rgba32Float`
frames, so it cannot be scheduled after an OCIO display/output transform or an
ICC device transform. Strong downscales first build full-frame 2x box-prefilter
levels in working-linear light until the final reconstruction footprint is
bounded, then use two separable Lanczos3 passes over the requested visible
source region. Filtering is performed on premultiplied RGB and alpha and the
public output is restored to the compositor's straight/opaque-alpha contract.
The horizontal reconstruction texture is a typed
`PremultipliedCoverage` frame; pass uniforms are derived from frame descriptors
rather than axis-specific assumptions, so a resource cannot be premultiplied in
the shader while remaining mislabeled in the renderer resource table.
Plans reject more than 2:1 scale anisotropy, and prefiltering continues while
either axis exceeds the bounded 4x reconstruction footprint, so the shader
never silently truncates taps for malformed non-Viewer requests.

`GpuViewerSpatialRuntime` owns its pipelines, private prefilter/intermediate
textures, typed output resource, frame IDs, and cumulative pass/pixel
diagnostics. Private pyramid levels never enter app or UI caches. Real-wgpu
readback tests prove 1:1 sample preservation, linear-light checkerboard
downscaling, normalized crop coordinates, and mandatory RGBA32F working input.
The app/UI integration must provide presentation geometry; it must not
reinterpret this spatial filter or resample display/device code values.

Two opt-in physical spatial tests execute this production runtime. The pixel
reference reconstructs coverage-weighted RGB and alpha independently in f64
on the declared Float32 sample grid and intermediate storage. The short 4K
diagnostic records actual pass-boundary timestamps, the complete Float32 pixel
digest, and explicit fixture-upload/readback limitations. It is diagnostic
evidence only, not the full Window realtime or commercial performance gate.

## OCIO GPU Integration

`mondrian-renderer::OcioGpuShaderCache` is the renderer-side cache for OCIO GPU
shader extraction. It accepts color-space and display/view requests, calls the
core OCIO extraction boundary, and returns a shader plan with shader text length,
shader hash, texture/uniform counts, and the OCIO processor cache id.

This is the stable boundary before concrete backend execution. The cache must
not create device objects itself; shader modules, bind groups, LUT textures,
fullscreen wrappers, pipelines, and render-pass nodes belong to the backend
prep/object runtimes. Renderer diagnostics should track cache hits, misses, and
extraction failures so preview performance work can distinguish shader planning
cost from actual frame execution cost.

`OcioGpuShaderCache::prepare_wgpu_execution(...)` validates the shader-side
wgpu resource contract and returns a blocker-free execution plan when that
contract is internally consistent. Concrete backend failures must surface later
from `OcioGpuWgpuBackendPrepRuntime` or `OcioGpuWgpuBackendObjectRuntime`, not
as stale "not prepared" blockers in the planner.

The same preparation step also returns an `OcioGpuWgpuResourcePlan`. This plan
is the renderer contract for the future native pass: the OCIO binding contract
reported by the GPU shader descriptor, the separate Mondrian fullscreen wrapper
contract for input sampling/output location, input/output frame resource counts,
LUT texture counts, uniform buffers, samplers, bind group entries, bind groups,
and stable resource/pipeline-layout hashes.
`OcioGpuWgpuResourcePlan::for_shader_plan(...)` is a fail-closed validation
boundary. It rejects OCIO descriptor inconsistencies such as mismatched
texture/uniform counts, texture bindings before OCIO's `texture_binding_start`,
texture bindings overlapping the reserved uniform binding, missing uniform
buffers, duplicate resource indices/bindings, empty resource names, zero
texture extents, or empty LUT payloads before backend layout planning begins.
It is not a fake resource allocation layer; concrete `wgpu::ShaderModule`,
`wgpu::Texture`, `wgpu::BindGroupLayout`, `wgpu::BindGroup`, and pipeline
objects must still be created by the backend compiler/upload layer before
the Viewer or Export renderer execution Session records a native pass.

`OcioGpuWgpuBackendPrepRuntime` is the renderer-owned pure-preparation runtime
for this path. It owns the resource-layout cache and wrapper Naga artifact
cache, and turns one `OcioGpuShaderPlan` into an
`OcioGpuWgpuPreparedStaticPipeline`: prepared OCIO resource layout, wrapper
input binding plan, pipeline layout plan, wrapper link/source artifacts,
validated stage-split Naga wrapper modules, and the render-pipeline descriptor.
It creates no concrete wgpu objects; backend object caches consume this static
pipeline afterward.

`OcioGpuWgpuBackendObjectRuntime` is the renderer-owned concrete-object runtime
for that static pipeline. It uploads OCIO LUT and uniform payloads, validates
the packed bind-resource contract, creates the OCIO bind group, creates a
stable wrapper input bind-group layout, prepares wrapper shader modules,
pipeline layout, render pipeline, and render-pass node, then caches the whole
object bundle by resource/layout/module/output-format contract. Per-frame
wrapper input bind groups must be created from the stable
`OcioGpuWgpuPreparedWrapperInputLayout` so the bind group remains compatible
with the render pipeline layout.

`OcioGpuWgpuResourceCache` prepares and caches the backend binding-layout
contract derived from that resource plan. OCIO bind-group entries use the
descriptor set, uniform-buffer binding, texture binding start, and LUT binding
indices reported by OCIO rather than inferred WGSL text or count-based slot
assignment. Because wgpu separates texture-view and sampler bindings,
`OcioGpuWgpuSamplerBindingPolicy` derives deterministic sampler bindings after
the OCIO texture/uniform range and keeps the mapping by OCIO texture index,
dimension, sampler symbol, and interpolation policy. Mondrian wrapper resources
stay in a separate wrapper contract. This cache reports hits/misses
independently from OCIO shader extraction. It is the handoff point for backend
layout/object creation; it still creates no concrete device objects.

`OcioGpuWgpuBindGroupLayoutDescriptorPlan` turns the pure OCIO and wrapper
layout contracts into wgpu-ready bind-group layout descriptors. OCIO LUT
textures are declared as non-filterable 32-bit float sampled textures and their
paired samplers are non-filtering for portability; hardware linear filtering of
`R32Float` / `RGBA32Float` LUT textures must be enabled only through an explicit
device-feature policy. The fullscreen wrapper shader therefore remains
responsible for honoring OCIO's nearest/linear/tetrahedral/cubic interpolation
semantics, either manually or through a feature-gated hardware-filtering path.

`OcioGpuShaderTranslationCache` is the next boundary toward native execution.
It parses OCIO GLSL-family shader text through Naga, validates the module, and
caches successful Naga IR artifacts by source shader hash, OCIO binding-contract
hash, stage, source language, and target language. Optional WGSL is emitted only
as debug/diagnostic output; it is not the canonical execution artifact. Backend
module caches must create shader modules from `wgpu::ShaderSource::Naga` so
Mondrian avoids a GLSL-to-WGSL text round trip in the execution path.
Translation failures remain structured diagnostics, not fallbacks.

`OcioGpuWgpuLutUploadPlan` is the texture-upload handoff. It carries OCIO LUT
payloads copied from the GPU shader descriptor as-is, including texture/sampler
symbol names, binding indices, dimensions, channel packing, interpolation
policy, value hashes, and the raw `f32` values. Upload code must use
this plan rather than reconstructing LUT values from shader text or generated
WGSL.

`OcioGpuWgpuPackedLutUploadPlan` validates payload lengths against OCIO
metadata, preserves single-channel LUTs as `R32Float`, and expands RGB LUTs to
`Rgba32Float` with alpha set to `1.0` because wgpu has no portable RGB32Float
sampled texture format. `OcioGpuWgpuLutUploader` is the concrete backend
boundary that creates `wgpu::Texture`, `wgpu::TextureView`, and
portable non-filtering `wgpu::Sampler` objects from that packed plan while
preserving OCIO interpolation metadata in the resource plans. Upload success
alone still does not make the color pass executable.

Monitor ICC calibration uses a separate typed processor after OCIO display/view
output. `GpuDisplayCalibrationPlan` accepts only an encoded float frame in the
same standard source space used to build `DisplayCalibrationLut3d`, and produces
a `Device(calibration_key)` / `DeviceFloat` frame. That calibration key is the
complete 32-byte ICC identity and is carried through the frame descriptor and
every `GpuColorFrameHandle`; LUT and pass bindings retain complete sampled-LUT
identity as well. The derived `u64` diagnostic projection cannot authorize
equality, a cache hit, or a pass. The backend uploads the cube as RGBA32F and
performs explicit trilinear interpolation with
`textureLoad`; this avoids requiring `FLOAT32_FILTERABLE` and keeps CPU/GPU
sampling rules identical. Real-wgpu tests read back the pass and compare it
against the core CPU reference. `GpuDisplayCalibrationRuntime` caches pipelines
by target format and LUTs by the complete fingerprint plus edge size, while
retaining only the current device-RGB output frame. Runtime diagnostics count
pipeline builds, LUT uploads, and records. The app combines this processor proof
with the explicit opaque sRGB-surface code-value carrier before unblocking ICC.
Viewer execution first composites its explicitly bound canvas backdrop in
display-linear light using the shared OCIO identity transforms and a GPU matte.
Its opaque re-encoded monitor signal alone enters the ICC LUT; canonical
Program Output and scope taps keep their original coverage. The existing
color-runtime frame table owns the three intermediate textures through GPU
completion, and active working-set admission counts each allocation once.

`OcioGpuWgpuUniformUploadPlan` is the uniform-buffer handoff. It carries OCIO
uniform names, types, offsets, value counts, and copied values. The packed
uniform buffer uses OCIO's reported `buffer_offset` and `uniform_buffer_size`
rather than inferred shader layout, and `OcioGpuWgpuUniformUploader` creates the
matching `wgpu::Buffer`. Unsupported uniform payloads, offset overflows, and
out-of-bounds writes fail closed before a GPU object is created.

`OcioGpuWgpuShaderModuleCache` is the first concrete backend-object boundary.
It validates that an `OcioGpuTranslatedShader` and `OcioGpuWgpuResourcePlan`
share the same shader hash and expanded OCIO binding contract before creating a
`wgpu::ShaderModule` with `wgpu::ShaderSource::Naga`. It deliberately does not
create bind groups or the final fullscreen render pipeline; those remain
explicit native blockers until the wrapper shader contract and render pass are
implemented and verified.

`OcioGpuWgpuBindResourcePlan` is the bind-resource validation boundary between
packed OCIO payloads and concrete bind-group creation. It validates that packed
LUT textures and packed uniform buffers share the resource key, binding indices,
texture/sampler symbols, extents, dimensions, and source-value hashes required
by `OcioGpuWgpuResourcePlan`. The plan also keeps Mondrian's fullscreen wrapper
input texture/sampler bindings in a separate wrapper bind group.

`OcioGpuWgpuBindGroupPreparer` is the concrete backend-object boundary for bind
groups. It validates uploaded LUT textures, uploaded samplers, and uploaded
uniform buffers against `OcioGpuWgpuBindResourcePlan` before creating the OCIO
resource `wgpu::BindGroup`, and it creates the separate fullscreen wrapper
input bind group from a GPU frame texture view and sampler. Creating these bind
groups is necessary but still not sufficient for native execution:
`can_execute()` must remain false until the fullscreen wrapper shader and render
pipeline/render-pass node consume those bind groups and prove preview/export
consistency.

`OcioGpuWgpuPipelineLayoutPlan` composes the OCIO resource bind group and the
wrapper input bind group into a stable pipeline-layout contract, and
`OcioGpuWgpuPipelineLayoutPreparer` can create the concrete
`wgpu::PipelineLayout` once both bind groups have been prepared.
`OcioGpuWgpuFullscreenShaderContract` records Mondrian's fullscreen vertex and
fragment entry points, output location, and draw topology.
`OcioGpuGeneratedProgramContract` analyzes the OCIO-generated source using the
function name, pixel variable, and resource prefix configured by
`mondrian-core`; it distinguishes callable OCIO programs from complete fragment
shaders or unknown source shapes. `OcioGpuWgpuWrapperLinkPlan` combines that
program contract with Mondrian's fullscreen wrapper contract and reports
structured blockers such as missing function names, missing pixel variables, or
complete fragment shaders that must be split before wrapping.
`OcioGpuWgpuWrapperShaderSourceArtifact` is the next boundary in that chain: it
generates stage-split GLSL source artifacts from a linkable OCIO callable
program plus Mondrian's wrapper contract, strips duplicate GLSL version
directives from the fragment source, carries stable stage/link hashes, and fails
closed when the link plan still reports blockers. The combined source is
diagnostic text only. Because these are stage-split GLSL artifacts parsed by
Naga, the backend entry point for each stage is `main`; vertex and fragment
stages live in separate modules.
The wrapper snapshots incoming alpha before calling the OCIO-generated RGB
program and restores it afterward. CPU execution uses OCIO's strided RGB
processor on interleaved RGBA for the same contract. Program color transforms
therefore cannot perturb straight or premultiplied coverage; alpha and data
semantics stay owned by the compositor rather than the display processor.
`OcioGpuWgpuRenderPipelineDescriptorPlan` consumes the wrapper-link plan and
captures the output target format plus render-pipeline descriptor hash.
`OcioGpuWgpuWrapperShaderModuleArtifactCache` translates the wrapper source
artifact into validated vertex and fragment Naga modules, keyed by wrapper
source hash, link hash, pipeline-layout hash, render-descriptor hash, and output
format. WGSL remains diagnostic output only.
`OcioGpuWgpuWrapperShaderModuleCache` creates the concrete vertex/fragment
`wgpu::ShaderModule` pair from those Naga artifacts, and
`OcioGpuWgpuRenderPipelineCache` validates the descriptor, concrete pipeline
layout, and wrapper module metadata before creating the fullscreen
`wgpu::RenderPipeline`. `OcioGpuWgpuRenderPassNodePlan` and
`OcioGpuWgpuRenderPassRecorder` are the final backend-node boundary: they
validate the pipeline, OCIO bind group, wrapper input bind group, target format,
and target resource key before recording a fullscreen draw into an existing
command encoder. `RenderGpuColorPassSchedule` is the renderer-facing execution
binding above that recorder. It validates concrete input/output
`GpuColorFrameHandle` values, creates the wrapper input bind group from the
scheduled transform's wrapper contract, converts the output frame view into the
OCIO render-pass target, and records through the shared recorder.
`record_wgpu_from_resources` is the resource-table-backed entry point for
preview/export frame evaluation. App and export code must not reassemble OCIO
bind groups or render-pass targets independently.

`GpuColorFrameResourceTable` is the shared resolver for GPU-resident color
frames. It maps typed `GpuColorFrameHandle` ids to backend payloads, and every
lookup revalidates the handle's descriptor and texture format against the stored
entry. This prevents stale texture reuse when a resource id is recycled across a
different color space, domain, encoding, extent, or target format. The concrete
wgpu payload is `GpuColorFrameWgpuResource`, which owns the texture, default
view, and sampler used by fullscreen color passes.

`GpuColorFrameAllocationPlan` creates empty GPU color targets/intermediates
with a shared usage contract for upload, sampling, rendering, and readback.
`GpuColorFrameUploadPlan` packs CPU boundary frames for upload: linear
`CpuColorFrame` data is explicitly packed as `Rgba32Float`, while encoded
`CpuEncodedColorFrame` data is packed as `Rgba8Unorm`. `GpuColorFrameUploader`
materializes those plans into `GpuColorFrameWgpuResource` entries. Preview and
export frame evaluation should fill the shared resource table through these
plans before calling `record_wgpu_from_resources`.
`RenderGpuOutputStageResourcePlan` is the bridge from `RenderColorStagePlan` to
those concrete resource plans: it consumes the explicit
`UploadToGpu -> GpuColorTransform -> optional ReadbackToCpu` stage shape,
allocates stable GPU frame handles, creates the CPU upload and output target
allocation plans, and produces a transfer-resolved GPU transform for
`RenderGpuColorPassSchedule`. Its materializer uploads and allocates wgpu
resources through `GpuColorFrameUploader`, validates both planned table slots,
and inserts the resources into `GpuColorFrameResourceTable` without leaving a
partially materialized stage when a contract conflict exists.
When the source stage shape includes `ReadbackToCpu`, the resource plan keeps
the matching `GpuColorFrameReadbackPlan` and exposes renderer-owned helpers to
resolve the output frame from `GpuColorFrameResourceTable` and record the copy.
`RenderGpuOutputBoundaryRuntime` owns this path's state for exactly one
execution owner. The Window Viewer retains it for one live GPU Session. Each
Export attempt constructs a different runtime inside its job-local visual
Session, reuses it only across that attempt's frames, applies attempt-local
backoff after failure, and releases it at the terminal gate. It combines the
OCIO shader cache, pure backend prep runtime, concrete backend-object runtime,
GPU color frame id allocator, and
`GpuColorFrameResourceTable<GpuColorFrameWgpuResource>` so callers do not split
those contracts across unrelated services or accidentally create process-wide
Viewer/Export residency.
`RenderGpuOutputBoundaryRuntime::record_wgpu_output_boundary_owned_backend(...)`
is the app/export-facing entry point that plans the boundary, prepares or reuses
the static/backend OCIO objects, derives the resource plan, materializes the
planned frames, schedules the matching `RenderGpuColorPassSchedule`, records
the OCIO fullscreen pass, and records the optional readback copy. Lower-level
renderer code may still call the stage or resource recorder with explicit
backend contexts after it already owns the validated backend objects.
The returned `RenderGpuOutputStageRecord` carries the same
`RenderColorStageDiagnostics` shape as the planned stage graph so app/export
telemetry can prove whether a frame used upload, native GPU OCIO, readback, and
which pixel budget was touched without reconstructing the plan externally. The
diagnostics include native blocker breakdowns for shader module preparation,
OCIO resource bind groups, fullscreen wrapper generation, and render-pipeline
preparation, so GPU readiness reporting does not collapse into a single opaque
blocker count.
Renderer owns a manual ignored smoke for this exact boundary:
`cargo test -p mondrian-renderer gpu_output_boundary_runtime_smoke_report_on_real_wgpu_device -- --ignored --nocapture`.
It requests a real headless wgpu adapter, records a working -> display output
boundary through `RenderGpuOutputBoundaryRuntime`, reads back the encoded
texture, compares it with the CPU reference path, and emits
`MONDRIAN_RENDERER_GPU_OUTPUT_JSON`. Setting
`MONDRIAN_RENDERER_GPU_OUTPUT_SMOKE_OUTPUT` appends the same JSON as a JSONL
record for perf dashboards. The JSON includes a versioned `health_report` as
its sole high-level contract. That report embeds the derived summary from the
raw stage/runtime diagnostics: native GPU output readiness, upload + GPU OCIO +
readback stage completeness, blocker-free execution, shader/backend runtime
readiness, readback byte completeness, expected readback bytes, and CPU/GPU
parity within tolerance, then adds fixed checks, root causes, actions, and
evidence. The renderer exposes that contract through
`RenderGpuOutputHealthReport` plus the serializable frame/stage/runtime report
types, so smoke output and downstream tooling share one schema owned by
`mondrian-renderer`. Schema v2 names the boundary input explicitly as
`working_color_space`; an output-boundary report must never relabel its
scene-linear input as an external camera/display `ColorSpace`. This smoke proves
renderer-side upload + native GPU OCIO + readback sequencing; it does not prove OS
swapchain/display-management correctness, which remains the app-window display
contract's responsibility.
The app UI wgpu window session owns one `RenderGpuOutputBoundaryRuntime` for
the surface/backend lifetime and traces its cache/resource diagnostics with the
frame renderer diagnostics. Viewer GPU output telemetry also derives a
per-attempt `health` summary from the last output-boundary outcome, final stage
diagnostics, display-boundary blockers, and presentation readiness. That summary
separates ready native GPU output, blocked display contracts, degraded
presentation readiness, missing output textures, record failures, and external
texture registration rejection without making dashboards reconstruct the state
machine from counters. Setting `MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT` appends those
viewer diagnostics as JSONL from the live app window, including sequence id,
timeline frame, preview dimensions, external texture key, output target, output
color space, tone-map flag, optional OCIO display/view, frame residency
diagnostics, and cumulative health counts for
ready/degraded/blocked/failed/rejected/waiting outcomes. Frame residency reports
whether the candidate was CPU-decoded media, procedural GPU-native content, or a
mixed stack; whether working composition was CPU or GPU resident; whether input
transform was CPU OCIO or GPU-native; upload/readback/native bridge-copy counts;
and whether the frame is truly zero-copy/low-copy. The same
records also carry the latest structured viewer color rejection and its machine
issue summary when missing-metadata policy rejects preview media. This gives
playback/scrubbing sessions a persistent health stream that can be budgeted and
correlated back to specific frames in addition to trace logs; the
`viewer_gpu_output_budget` developer binary consumes that JSONL and exits
non-zero when the configured health thresholds or display-issue thresholds are
violated. It emits a versioned health report for CI walls and issue
attachments. That report carries the diagnostics stream source path and keeps
the raw budget summary intact, including
structured display issue reason counts, payload-blocker counts, aggregated
media issue counts, stage counters, and last health flags, then adds fixed
diagnostic checks, root causes, actions, and evidence across capture integrity,
viewer output state, GPU color path, display contract, display capability
drift, and media color policy. Display capability drift must not collapse into
one opaque bucket: reports should distinguish refresh churn, issue-after-refresh
correlation, HDR tone-map headroom drift, surface-format set drift, per-format
color-space capability drift, present-mode drift, and alpha-mode drift. Reports
must use this single structured shape
instead of parsing trace text, reconstructing readiness from ad hoc counters,
or depending on a legacy summary-only output. The same session also owns
the display-output contract for the current wgpu 30 surface and monitor:
selected sRGB surface
format, selected `SurfaceColorSpace`, SDR/HDR mode, available surface formats,
per-format surface color-space capabilities, `display_hdr_info` and tone-map
headroom diagnostics, present modes, alpha modes, and monitor fingerprint.
The validation-only real-window recovery seam assigns separate monotonic
identities to that native Surface and to the wgpu Device/progress generation.
It can replace both only after the previous Device's complete Adapter envelope
and whole queue are retired. A reopened generation must submit the Viewer
external texture through the ordinary UI renderer and return
`AppUiFrameResult::Presented` for the exact pre-reopen Timeline/color/display
contract. Surface configuration, a Headless render, or a new Device without a
presented matching picture is not recovery evidence. The narrow local runner
accepts low-copy CPU upload as a valid Surface exercise but preserves its
`Degraded` residency facts; native decoder-surface residency is qualified by
the separate high-bit-depth/native-surface matrix.
Viewer preview evaluation now splits at the correct boundary:
`app::preview_runtime::PreviewProductionRuntime` resolves the timeline and
composites a working-space
`CpuColorFrame`, while the app window validates the requested display boundary
against that contract and records the display/output boundary through the
session-owned GPU runtime. Unsupported presentation requests, such as HDR output
on an SDR-only surface, Display P3 output on an sRGB surface, Rec.2020 SDR output
with no direct wgpu presentation color space, or camera-log output treated as a
display space, are structured blockers rather than implicit SDR or OS/backend
fallbacks. Window resize, scale-factor, and move events refresh the
display-output contract. When that contract changes, the window unregisters the
previous external preview texture, clears output-runtime frame resources, and
marks the viewer frame dirty; if the selected surface format changes, it also
reconfigures the surface and rebuilds the frame renderer for the new format. A
selected surface color-space change follows the same rebuild path. The preview
service may keep a CPU `RasterImage` as the correctness/fallback path, but it
does not own wgpu objects and must not create short-lived GPU output runtimes
inside CPU media workers. After a concrete Window recording/device-generation
failure, the App switches the current semantic generation to a dedicated
one-worker, one-queued-request CPU fallback Adapter. It requests
CPU-addressable media, runs canonical basic effects/composition plus Program
Output and monitor color transforms off the Window thread, publishes a
validated sRGB raster through the existing Frame Store and presentation
ticket, and drops late generation/epoch results. This is real execution rather
than a diagnostic-only `CpuFallbackRequested` state. Creation of a replacement
healthy GPU generation explicitly exits fallback and invalidates the old
execution generation before GPU admission resumes.
That Adapter's single scheduling worker is not the pixel-kernel parallelism
authority. Its retained `TimelineCompositeScratch` owns the bounded CPU Visual
Execution Module used by Export as well: full-frame Normal blends and Cross
Dissolve may dispatch to that owner-local pool, opaque Dissolve may use
runtime-selected SIMD, Adjustment passes reuse the transferred base allocation,
and Transition endpoints reuse grant-bounded scratch. The pool, SIMD choice,
and scratch Implementation remain behind the compositor Interface so Window,
media, and Export Adapters cannot acquire a second execution interpretation.
Preview resolution is sampling density, not timeline geometry. Source and
sequence transforms are evaluated in their full authoring extents, then
`project_affine_to_sampled_extents` projects that affine into the decoded and
output sample extents (`S_output * T_authoring * inverse(S_source)`). A half-size
decode therefore preserves the authored fit instead of applying scale twice;
non-uniform sampled extents project both axes and translation independently.
CPU composition, nested sequences, and the GPU candidate handoff share this
contract. Code that changes preview scale must not rewrite clip transforms or
pretend sampled pixels are the source's logical dimensions.

During Half or Quarter playback recovery, a native decoder surface may feed a
spatial chain at the reduced Viewer density. This requires exact uniform
scaling of the entire source, no auxiliary inputs or raster growth, and a
scale-aware implementation for every stage. The current route admits radial
chromatic correction with affine Brightness/Contrast and RGB inversion. The
correction keeps offsets in original pixels and projects the original edge
radius onto the sampled grid. The cache identity includes the runtime divisor.
An authored small canvas, a layer transform, and a full-quality request each
retain the original spatial grid outside recovery. Export is unchanged.

The persisted `display_issue_summary` is not just a reason string: it carries
the active display target fingerprint plus current/selected/desired surface
format, color space, encoding, HDR mode, payload blocker, and support evidence
so smoke tooling can diagnose the exact presentation contract mismatch from the
JSONL report alone.
Display-contract refreshes are part of the same persisted evidence: the session
records structured resize / scale-factor / window-move events with previous and
next contract snapshots, allowing multi-monitor or swapchain reconfiguration
problems to be reconstructed from JSONL without depending on trace log
retention. When a subsequent display issue is emitted, it should preserve the
preceding correlated refresh event so diagnostics can attribute the blocker to
the contract transition that introduced it. Those refresh snapshots must carry
capability-difference evidence too, including available formats, per-format
color-space support, present modes, alpha modes, and HDR tone-map headroom, so
JSONL reports can show not only that the contract changed but why it had to.
The window session also owns viewer GPU output telemetry next to the runtime:
each preparation attempt records whether it skipped because the external
texture was already current, media was loading, the preview was unavailable, the
display contract blocked presentation, wgpu recording failed, the output
texture was missing, or the external texture was registered. Successful and
rejected registrations accumulate the actual `RenderColorStageDiagnostics`
returned by input and output color-stage records, so logs and smoke tests can
prove the main preview path used CPU source upload + GPU OCIO input + GPU
working composite + GPU output transform rather than inferring it from model
state. The frame-residency payload distinguishes `GpuOcio`, `CpuOcio`, and
mixed input-transform paths; `GpuOcio` still means low-copy until media decode
exports real GPU hardware frames.
The same JSONL also records preview preparation timing
(`prepare_attempts_timed`, accumulated/max/last microseconds). These timings
measure the window scheduling + wgpu recording boundary, not decoder latency;
decode/cache telemetry remains in the preview/media diagnostics.
Successful native frames also attach the cumulative
`GpuViewerSpatialRuntimeDiagnostics` snapshot (pipeline builds, records,
prefilter/Lanczos passes, and output pixels) to the Viewer GPU JSONL report;
spatial execution must not be inferred only from an external texture success.
Headless smoke tests cannot create this window/session boundary, so
`PreviewProductionRuntime::diagnostics()` separately reports GPU preview candidate
requests, ready/current/loading/unavailable outcomes, candidate pixels, and
external-frame handoff counters. Those counters prove the service produced a
working-frame candidate for the window path; they do not replace the
window-session telemetry for actual wgpu output recording.
The self-hosted UI renderer has an external GPU texture plane for that preview
path. `DrawCommand::ExternalTexture` carries only a stable renderer-owned key,
bounds, UVs, and tint; widgets and panel models do not own wgpu objects.
`ViewerFrameContent` is the widget/app-model boundary and can carry either a
CPU `RasterImage` reference or a GPU `ViewerExternalTextureFrame` key.
Workspace redraw preserves GPU preparation before the dirty model refresh so a
native candidate does not first force the CPU Viewer adapter to composite the
same frame. Zoom, dock, and surface-lifecycle handlers synchronously rebuild or
lay out the active widget, so preparation can read their current physical-pixel
geometry. The following refresh makes the registered texture visible in the
same redraw. If another model refresh changes geometry afterward, the widget's
strict presentation identity rejects the stale draw and the next redraw
reschedules the spatial/display tail.
`ViewerExternalTexturePresentation` is the stable producer/consumer identity
for a spatially prepared frame. It includes the visible output pixel extent and
a quantized normalized source region. Layout changes clear the advertised
external frame before the preview service evaluates its `Current` state, and
the widget refuses to draw a spatial texture whose identity does not exactly
match its current geometry. The app transfers the spatial output resource into
the OCIO runtime's shared frame table using the same frame-ID allocator; it
does not copy the texture or create a second ID namespace.
`AppUiFrameRenderer::register_external_texture_view` exposes the renderer
registry to the app window/runtime layer, while `UiRenderer` owns the concrete
bind group for the current backend lifetime. The window unregisters the
previous viewer GPU texture key and clears obsolete output-frame resources when
recording a new preview output, so playback does not leak per-frame texture
bindings. Missing external keys render a visible diagnostic fallback while
incrementing `failed_external_textures`. Viewer preview GPU output registers
the final display-encoded texture through this plane instead of converting it
into a CPU `RasterImage` or placing full-frame video into the raster image
atlas.
`GpuColorFrameReadbackPlan` records the matching GPU-to-CPU boundary for final
encoded output. It aligns copied rows to wgpu's copy-buffer requirement and
unpacks padded mapped bytes into `CpuEncodedColorFrame`. Only
`Rgba8Unorm` / `EncodedRgba8` readback is defined here; float or half-float
targets require explicit conversion before readback.

`RenderColorTransformGpuPlanner` is the renderer color-boundary planner that
connects typed frame descriptors and `RenderInputTransform` /
`RenderColorTransform` requests to the OCIO shader cache. It produces a
descriptor-level GPU plan with the OCIO request, prepared wgpu resource
contract, native blockers, transform diagnostics, and explicit CPU
upload/readback boundary flags. This is the only place color-transform
scheduling should ask whether a GPU OCIO path is ready; CPU execution remains
the correctness executor until the plan reports no native blockers and the
renderer execution Session owns GPU-resident frame handles.

`RenderColorStagePlanner` is the scheduling layer above CPU and GPU color
executors. It emits an ordered `RenderColorStagePlan` containing CPU transform,
GPU color transform, upload, and readback nodes. Preview and export scheduling
should consume this stage plan instead of branching independently on CPU/GPU
state, so transfer cost and GPU blockers remain visible to diagnostics and
performance budgets. Once a planned GPU stage has concrete source/target
`GpuColorFrameHandle` values and a matching backend render-pass node,
`RenderGpuColorPassSchedule` validates those pieces, prepares the wrapper input
bind group, and records the fullscreen pass into the caller's command encoder.

## Allowed Readback

Readback is allowed for:

- final CPU encode paths until GPU encode exists
- thumbnails or cached previews that explicitly require CPU pixels
- tests/golden images
- debug/profiling captures
- interoperability with CPU-only effect providers, including native-format plugins

Readback is not allowed as an invisible hop between ordinary render passes. All
readback callers must use `GpuColorFrameReadbackPlan`; ad hoc
`copy_texture_to_buffer` logic belongs in lower-level experiments only.

## Display and Export Boundary

Display owns swapchain/surface presentation. Export owns encode scheduling and file
output. Neither should reinterpret timeline state; both consume the same evaluated
render plan and color-management context.

The renderer-owned `RenderGpuOutputBoundaryRuntime` is the execution boundary for
native GPU final-output boundaries in both display and export paths. Export code
must call the shared runtime with an export boundary, then serialize explicit
`gpu_output_attempts`, `gpu_output_cpu_fallbacks`, and
`gpu_output_fallback_reasons` into its color report instead of hiding fallback as a
local "works well enough" path. A successful export path must not assume that a
scheduled GPU plan executed if the runtime returns no materialized readback handle or
no recorded stage/runtime evidence.

The generic encoder path still reads back encoded pixels and reports that
residency boundary explicitly. A separately qualified Windows HEVC route may
instead detach the root GPU output from the Renderer pool and pass it through
`D3D12ResidentEncodeAdapter`. That Adapter records one D3D12 Video Processor
conversion from RGBA8/RGBA32F to an FFmpeg-owned NV12/P010 surface on the exact
Renderer device. The route is GPU-resident and performs zero host readbacks,
rawvideo writes, or CPU-to-encoder uploads; it is not described as literal
zero-copy because the RGB-to-YCbCr conversion remains a real GPU operation.

The Windows same-device import submission retains both the decoder's AVFrame
lease and an explicit `ID3D12Resource` COM lease through a two-stage renderer
completion protocol. Acquire, wgpu sampling, and release command lists all
refer to that physical resource, so abstract decoder ownership alone cannot be
used as queue-lifetime evidence. The wgpu work-done callback first proves the
shader read completed. Only then may the Adapter submit the transition back to
`COMMON` and its completion fence. The AVFrame and COM resource retire after
that second fence completes, so FFmpeg cannot reuse the surface on a Video
Decode command list while Direct work still owns shader-resource state. Failed
or uncertain submissions quarantine both leases for the backend lifetime. The
in-flight table is also exclusive by physical `ID3D12Resource` identity: a
second Viewer candidate for an already-submitted decoder surface receives
backpressure until the first candidate completes both stages, preventing
overlapping independent state-transition chains for one texture.

The Adapter owns the cross-queue contract. The direct queue signals source
readiness, the Video Process queue waits, transitions source and destination to
VIDEO_PROCESS_READ/WRITE, executes conversion, restores the source to
RENDER_TARGET and destination to COMMON, then signals both the FFmpeg surface
fence and a completion fence. A direct-queue wait is enqueued before the
detached source lease may return to the Renderer pool. Any error after native
submission retains the source and destination as poisoned resources until
Adapter retirement; they cannot be silently recycled under unknown state.

Linux and macOS use one shared RGB-to-YCbCr WGSL kernel, with the same range,
Rec.709/Rec.2020 coefficients and chroma sampling. The Metal adapter imports one
private MTLBuffer into the active wgpu device, writes packed NV12/P010 words,
then blits the two planes into the codec-owned CVMetalTextures. Both the exact
wgpu submission and the actual Metal command-buffer completion are observed
before releasing the source lease or promoting the encoder input. Metal's
completed handler carries no borrowed surface. Timeout quarantines the source,
destination and GPU parents instead of recycling them under uncertain state.
The bridge allocation is included once in the unified-memory resource grant;
GPU and CPU views do not each incur a full second allocation charge. Encoded
Float32 output stays Float32 on compute-capable adapters, while D3D12's source
precision admission remains its independently qualified contract.

Only the narrow exact HEVC contract is admitted. Full-range PQ, authored static
HDR metadata, active Legalizer/VBV constraints, unsupported codecs or pixel
formats use the complete reported rawvideo path. D3D12 additionally rejects HLG.
Before native conversion, exact backend or input admission may select that path;
conversion/submission failure is terminal. Renderer and Media diagnostics count
resident submissions and actual native shutdown while proving zero host-transfer
operations. The ordinary post-encode validation remains authoritative. These
HEVC adapters do not qualify the separate H.264 rawvideo delivery path.

## Viewer Resource Reuse

Viewer spatial prefilter, separable Lanczos, working composite, OCIO output,
fused signal-monitoring output, and optional ICC display-calibration output
textures share one device-scoped, exact-contract, byte-bounded resource pool.
Signal monitoring adds at most one active output texture, retains its pipeline
and uniform buffer, updates the uniform payload through `Queue::write_buffer`,
and performs no pass or texture allocation when every warning is disabled.
Renderer caches must use a security-supported `lru` dependency. Dependency
upgrades must preserve VRAM budgets, eviction order, and exact cache-key
semantics; renderer tests and `cargo deny` jointly guard that contract.
The working compositor also owns one fixed 128-slot, dynamically-offset uniform
arena. Per-pass uniforms use ordered `Queue::write_buffer` writes into that
persistent buffer and one persistent bind group; frame cleanup resets only the
slot cursor after submission, eliminating steady-state uniform-buffer/bind-group
creation without a device poll or CPU wait. Arena capacity, writes, high-water
mark, resets, and fail-closed exhaustion are exposed as runtime diagnostics and
persisted in both Window GPU-output JSONL and the existing headless performance
summary, so steady-state reuse regressions do not require a new stress harness.
Frame-local handles remain strongly typed and monotonic, while submitted texture
storage is returned to the pool without a CPU completion wait and reused only
through ordered queue semantics. Device reset first returns every stage's frame
resources and then clears the shared pool, preventing stale-device reuse.
## Platform-matrix GPU evidence

The platform/driver/display matrix uses one checked-in, backend-neutral GPU
gate profile for DX12, Metal, and Vulkan. Each of its eight exact Cargo tests
emits a create-only schema-1 measurement file from inside the real-device test:
adapter name/vendor/device/backend plus finite measured values. The external
serial supervisor preserves stdout/stderr, requires exactly one passing and no
skipped test, applies the profile's `at_most`/`at_least` limits, and wraps the
test-emitted bytes in a row-bound schema-2 receipt. Source replay verifies the
profile bytes, exact test target/name, Cargo result, measurement hash/value,
runtime image, and active adapter again. A hand-authored passing wrapper or a
test exit code without measurements cannot qualify a row.
Every measurement also carries an attestation emitted inside the exact test
process: the pre-issued authority challenge, row/source/runtime identity,
current test-image SHA, process ID, and trusted supervisor SHA. The supervisor
records exact argv and bounded start/end/exit evidence, so synthetic stdout or
a detached measurement envelope cannot satisfy source replay.

# Realtime visual performance qualification

The Renderer owns the versioned `realtime_visual_gpu_matrix_v1` decision
contract. Its ignored hardware producer records the production
`ViewerGpuExecutionRuntime`, rather than a standalone shader microbenchmark,
for two immutable workloads: four-layer 3840×2160 at 60 fps and two-layer
7680×4320 at 30 fps. Every contributing layer executes two fused point
Effects; both workloads produce PQ Program Output in an RGBA16F carrier and
run demand-driven RGB-parade scopes from the Program Output tap.

RGB-parade scopes keep one exact waveform count plane per channel. Their RGB
histograms are the deterministic column reduction of those same planes, so the
GPU aggregation pass does not repeat three contended global atomic writes for
every source pixel. A bounded follow-up compute pass reconstructs the exact
integer histogram counters before visualization; luma mode applies the inverse
choice and derives its luma histogram from its waveform. CPU-reference readback
tests cover both modes, high-entropy bins, excursions, vectors, and tail pixels.

Exact counts refer to integer aggregation after signal classification. UNORM
texture conversion and [WGSL floating-point evaluation](https://www.w3.org/TR/WGSL/#floating-point-evaluation)
can round differently from CPU division and fused multiply-add, especially at
a histogram or vectorscope boundary. The high-entropy regression retains every
input pixel and checks its backend classification against a double-precision
color oracle with an accumulated f32 signal error bound. A separate scalar GPU
dispatch shares the production color functions but performs no aggregation;
CPU summation of its per-pixel keys must then match every production histogram,
waveform column and vectorscope counter exactly. This introduces neither a
count tolerance nor a production readback path. Software Vulkan CI exercises
this correctness contract and does not qualify physical GPU performance.

When the adapter advertises wgpu subgroup operations, device creation requests
that optional feature and the aggregation shader uses a one-dimensional
256-invocation workgroup. For each four-pixel key vector it elects one active
key group in the hardware subgroup, sums that group's integer increments, and
issues one exact global atomic; unmatched keys retain the original exact
atomic operation. The result does not depend on media identity, pixel-pattern
recognition, decimation, or relaxed binning. Adapters without subgroup support
retain the original 16x16 shader and dispatch. Per-frame runtime evidence
records which variant executed, and CPU-reference tests cover low-entropy,
high-entropy, floating-point excursion, vector, and tail-pixel inputs.

The producer uses the bounded asynchronous Viewer timestamp-query ring.
Headless production device creation requests the supported frame-timing
features. When both timestamp and encoder timestamp features are available,
the existing encoder-marker mode is used. Otherwise, basic timestamp support
can time the actual render/compute passes through the same production
`GpuCommandEncoder` interface. A leading copy receives one measured compute
workgroup with a storage write before that copy, because an empty Metal pass
can be elided and leave its timestamp at zero. This instrumentation executes
only in pass-timestamp mode and its cost remains in the GPU interval; it adds
no rendering or color authority. Native-import prefix timing still requires
its encoder feature pair;
frame timing support does not imply prefix timing support.

The pass mode has 16 query slots and at most 256 measured passes per frame in
the Headless owner. Query overflow drops timing coverage while recording the
unchanged workload. The first measured boundary and final real pass timestamp
bracket the recorded Viewer command scope, including leading plane uploads and
intervening encoder copies/clears. Trailing unmeasured commands, commands
across an unmeasured stage boundary, conflicting
timestamp writes and invalid stage order produce typed coverage errors instead
of partial execution samples. Queue `write_buffer`/`write_texture` traffic,
decode work and presentation are outside this encoder timing span; it is not
all queue traffic or end-to-end Viewer latency. Semantic stage markers are
shared across both timing modes.

The native Window owner enables actual-pass timing only when
`MONDRIAN_RENDER_PROFILE` is enabled. Its ring has eight query slots and at
most 64 measured passes per frame. Exhaustion discards timing coverage without
changing the recorded workload. Submission and sample logs bind query identity
to the owning device generation; reopen does not reuse that identity. The ring
follows that same generation across Startup/Workspace window replacement;
preparing a replacement window shell does not create a second query ring. Counter
readback remains owned by the existing generation retirement envelope. After
the initial queue barrier, the device progress owner continues nonblocking
polling until deferred counter callbacks and the other retirement resources
prove safe release. Timing errors do not authorize early resource release or
replace the renderer's result with a fallback.

On macOS, the product establishes its `NSApplication` subclass before winit
creates the shared application. Public AppKit `terminate:` requests enter the
current Window run's existing UI action queue as the same guarded Quit action
used by window close. The event-loop proxy sends only a wake hint; queued hints
cannot move an old run's actions into a new run. Winit retains its delegate.
Saving, cancelling, native GPU retirement, App shutdown and background runtime
closure stay with the existing consuming owners. Opt-in profiling logs those
owners' final GPU receipt and independent closure results before log flushing;
normal process exit alone is not their proof.

The standalone scopes and Standard View gates use the same actual-pass
recorder through `GpuTimestampPassIntervalTimer`. A consuming receipt binds
the measured command interval to its query allocation. This synchronous gate
timer admits one interval until the exact submitted work, query resolution and
counter read have completed; abandoning a receipt cannot reopen query admission.
Its receipt proves elapsed time without inventing Viewer stage attribution.
The consuming sample retains raw counter pairs and the counter period for every
actual pass. These expose inter-pass copies, scheduling gaps and legal stage
overlap; even an individual pass span may include GPU preemption. Each pair
must be ordered internally, while complete elapsed time brackets the earliest
start and latest end across all pairs rather than assuming serialization.
Per-pass observations never
replace the complete interval used by the performance gate.
The scopes clear remains inside the measured span, including the leading anchor
cost, while counter readback remains outside. The existing workload, precision,
sample counts, cache gates and GPU/CPU time budgets are unchanged. Color View
and input-transform gates wait for all cold and warmup GPU submissions to
complete before measurement; submitting warmup work alone is not completion.
The reports retain this completion fact alongside the original warmup count.
Same-device display/surface transitions invalidate the Viewer frame-resource
generation after exact in-flight completion, without discarding immutable,
contract-keyed device pipelines. Spatial, calibration, signal monitoring and
scopes release their frame outputs; scope count buffers and display textures
are recreated. A detached old output cannot repopulate the new pool generation.
Calibration LUT reuse still requires its complete fingerprint, and no drawable
or frame texture is reused across that invalidation. Actual device replacement
retires the complete runtime and constructs a fresh one. This removes repeated
pipeline compilation at same-device transitions; first-use compilation of a
new pipeline contract remains a separate responsiveness concern.

Interactive Program Output/scopes preparation loans the existing device caches to
one bounded Renderer worker. `ViewerGpuBackendPreparation` freezes the
canonical Program color context and the existing local monitor policy; the
worker invokes the same production backend planner used by synchronous startup
and headless preparation. It has no frame, Timeline, demand or publication
authority. No second color cache, scopes executor or interpretation is created. The Window
admits the loan only after its exact GPU submissions have completed and before
consuming a frame candidate or presentation ticket. The Renderer also rejects
a loan while a recorded frame is still unsubmitted.

The frame table is cleared before transferring that one cache. Preparation
creates only device objects, so it cannot return an old frame or allocate a new
frame identity. A changed Program/monitor contract remains pending until its
own preparation has returned; completion of a superseded contract cannot mark
the new contract ready. The candidate's exact contract must match the canonical
prepared contract before recording. Existing frame deadlines, quality and
fallback rules remain unchanged. First-use input conversion and monitor adaptation are not covered by this preparation.
The worker publishes one payload-free native Window wake hint after returning
the cache. This requests a recording turn even if no Preview delivery changed;
it cannot mark a frame Ready. Window replacement transfers the same event route.
A late hint from a retired generation can request redraw, but only the current
cache, canonical contract and original ticket can authorize presentation.

Consuming Renderer retirement closes preparation admission, polls without
blocking the UI, drains the returned cache and joins the actually terminated
worker. `ViewerGpuRetirementReceipt.backend_preparation` records `NotStarted`,
`Returned` or `Panicked` separately from GPU queue completion and CPU upload
worker exit. A pending job cannot establish retirement completion; a lost cache
or panicked worker cannot establish a healthy receipt. The existing native
source and GPU completion barriers still govern resource release.
The input-transform gate uses the same complete pass interval on pass-boundary
GPUs. Exact frame-contract identity is separately audited through that command
recorder: no pass, copy, clear, query write or completion map is accepted as
hidden work. Its report carries `AuditedNoGpuCommands` and a null GPU timing,
never a synthetic zero or CPU duration. Executed matrix/OETF and input transforms
retain all original samples and the 5 ms budget; missing or incomplete hardware
timing still rejects qualification. No empty GPU submission is needed for an
actual resource alias.

The realtime HDR matrix holds the current and prepared presentation leases
through their exact GPU submissions during warmup and measurement. Before a
third picture is recorded the harness retires the oldest one. The Viewer's
additional callback cleanup slots do not authorize more physical pictures.
This bounds overlap between frames on pass-timestamp devices without
subtracting any overlap from the measured interval. Only the test harness
waits for slot turnover. Frame counts, resource grants and deadlines apply
unchanged on both encoder and pass timestamp paths.

Submitted query ownership remains live until actual work completion. The owner
then submits query resolution/readback in a separate command buffer; GPU queue
order alone cannot substitute for observing measured work completion on the
M4 Metal stage-counter path. Collection is asynchronous and nonblocking.
Incomplete scopes publish no execution sample but still retire their submitted
query slot through completion. The producer reports command-scope and per-stage
GPU timestamps separately from CPU command-recording time, and records
composite, fusion, color-stage, scope, presentation-lease, fallback, blocker,
and output-format evidence. A warm
snapshot and measured snapshot of the texture pool, OCIO shader/static
pipeline/backend caches, and scopes resources prove that the measured interval
does not allocate or prepare new GPU resources. Missing timestamp support,
partial samples, a weakened workload, warm-path creation, a readback/upload,
or a deadline miss fails closed under `sealed-required` policy.

The ignored UI `physical_surface_code_carrier_short_diagnostic` measures the
existing 4x-MSAA SDR carrier pass with real Metal timestamps. Its synthetic
RGBA8 raster, upload and counter readback isolate the Viewer image's UI blend;
they do not reproduce the full Window widgets, native surface, VideoToolbox
decode or shared-queue contention. Query resolution follows actual measured
work completion. All instrumentation is test-only; the production carrier and
color interpretation are unchanged.

The professional Viewer texture grant is Renderer-owned so the App and the
hardware gate cannot qualify different resource policies. Its 4 GiB idle and
active byte limits are demand ceilings, not eager allocations; memory-pressure
coordination may trim idle retention without changing active precision or
semantic admission. This budget is deliberately large enough to retain an 8K
RGBA32F working contract between frames. The gate cannot substitute an
unlimited test-only grant.

The ignored `gpu_alpha_quantization` integration diagnostic isolates the
production sRGB Program Output boundary from upstream composition. It uploads
the same 64×64 Float32 working raster for separate `Rgba32Float` and
`Rgba8Unorm` executions, then records every source/CPU/GPU Float32 bit pattern
and output byte. Four exact coverage bands (0, 0.25, 0.5, 1) expose whether
coverage changes before quantization or whether native UNORM conversion differs
from the CPU nearest rule. `MONDRIAN_GPU_ALPHA_DIAGNOSTIC_OUTPUT` names a
create-new JSON artifact; GPU absence and readback deadlines are errors, while
observed pixel differences remain diagnostic facts with `qualified: false`.
The test changes neither production quantization nor qualification tolerances.

## Linux VA-API DRM PRIME plane layout

The VA-API Vulkan plane Adapter accepts both one composed NV12/P010/P012
layer and FFmpeg's normal separate-layer DRM PRIME export. Separate NV12
uses R8 with GR88/RG88; P010/P012 use R16 with RG1616, matching FFmpeg's
VA-API DRM mappings. Each separate layer must contain exactly one plane in
luma/chroma order. The existing decoder surface contract supplies effective
bit depth and UV order; the Adapter does not infer color semantics from the
generic DRM channel names. Object indices, offsets, pitches, modifiers and
retained frame ownership flow unchanged into the existing Vulkan imports.
Wrong formats, missing or extra planes and unsupported auxiliary-plane layouts
remain explicit errors. This normalizes a legal descriptor representation,
without repacking pixels, CPU download or a second color path. Descriptor
regressions prove this contract only; real VA-API import still requires a
compatible device, driver, modifier and independent native qualification.

The producer contracts are documented by
[libva's DRM PRIME descriptor](https://github.com/intel/libva/blob/master/va/va_drmcommon.h)
and [FFmpeg 6.1 VA-API mapping](https://ffmpeg.org/doxygen/6.1/hwcontext__vaapi_8c_source.html).

The shared direct native Adapter now uses the same fused YUV + compiled OCIO
input pass as CPU YUV materialization. Texture-backed VA-API/Metal and CUDA
storage-buffer inputs differ only in physical sample fetching. The logical
encoded-source handle still validates the original color contract, but no
full-raster encoded RGB texture is allocated. The output remains the original
Float32 working contract. Native synchronization, queue submission and source
retirement are unchanged. Buffer and texture shaders have distinct canonical
pipeline identities; both consume the same YUV math and OCIO callable.
The fused pass is prewarmed through the original native import preparation.
CPU attribution records the combined pass in `yuv_record_us`; separate color
recording and frame-table extraction are absent (zero), not unmeasured work.
Real GPU parity compares both physical fetch routes against the original two
passes for SDR/PQ/HLG, full/limited range and scaled sampling. This removes one
126.6 MiB UHD intermediate without raising idle or active grants.

## Linux CUDA storage-buffer import

The shared production device creation entry adds external-memory and external-
semaphore FD extensions on NVIDIA Vulkan only when physically enumerated. It
preserves wgpu's requested limits, features and sole renderer queue; ordinary
unsupported devices retain explicit native admission failure. Window, Headless
and standalone Renderer use this same creation entry.

CUDA import matches the retained FFmpeg context UUID to the renderer UUID for
every frame. A CUDA producer event orders the Adapter's own transfer stream,
which clears allocation padding, copies the two visible NV12/P010 planes once,
and signals an exported Vulkan semaphore. The production wgpu submission waits
before acquiring the private buffer from external ownership and sampling it.
The raw acquisition barrier has its own command buffer; wgpu 30 forbids mixing
raw and wgpu encoding on one encoder. Both buffers use the same queue submission.
FFmpeg safe output performs a separate GPU copy before this bridge; the one-copy
claim applies to the bridge only. There is no CPU pixel download or
buffer-to-texture copy. The YUV decoder selects
a storage-buffer fetch implementation but shares interpolation, chroma location,
code-range interpretation, matrix conversion and subsequent OCIO with texture
inputs. P010 reads retain the existing MSB-aligned UNORM interpretation.

The move-only native transfer owner retains the source AVFrame, CUDA context
lease, stream/event, mapped external allocation, semaphore and Vulkan handles.
Pending queue waits are revoked on abandonment; an already consumed wait keeps
its semaphore owner through actual queue completion, including a concurrent
submit or unwind. Partial-open cleanup consumes the transfer stream before its
storage. Cleanup failure remains an unclosed owner, so Renderer retirement
cannot issue a successful closure receipt for it. A session-owned release worker
consumes foreign destructors outside wgpu resource/queue locks. It is joined by
the existing Viewer retirement owner; it submits no GPU work and owns no
Timeline, color, or playback decisions.

Storage capacity follows an explicit 256-byte row / 64-KiB allocation policy.
The active SourcePreparation byte estimate includes that capacity, in addition
to the two encoded/working textures. The existing texture count stays exact;
its byte budget also covers this native transfer storage. Vulkan requirements
must fit the admitted capacity before memory allocation, and physical device
storage limits remain admission constraints. This does not enlarge the grant
or retain an unbounded auxiliary pool.

CUDA import is reported as GpuBridgeCopy. Real device tests must separately prove
native decoding, pixel correctness, seek and lifecycle closure; compilation and
provider-only memory-transfer experiments do not establish product qualification.

CUDA foreign acquisitions publish memory, mapped-buffer, semaphore, stream and
event ownership only after the driver returns success. Failed calls cannot arm
cleanup with an unspecified output parameter. The shared acquisition seam has
fault-injection coverage for failed calls that modify both pointer and device
address outputs; this proves error-path ownership, not physical device qualification.

### Native decoded-pixel agreement

The opt-in `native_decode_pixel_parity` integration test feeds explicit fixtures
through the production isolated demux and both compact CPU YUV and native decode.
Linux uses CUDA fixtures. macOS requires tagged HEVC 10-bit 4:2:0, 4:2:2 and 4:4:4
fixtures and verifies CVPixelBuffer residency and P010/P210/P410 surfaces.
The direct Main10 P010, ProRes 422 P216, and ProRes 4444 routes also require
the actual
session's observed hardware property; FFmpeg-managed VideoToolbox sessions retain
unobserved execution rather than inferring it from their surfaces. A separate
Main10 motion/B fixture checks temporal identity across GOP seeks. Both routes use the same Viewer input, Program
Output, and monitor stages at seek targets across GOP boundaries. The existing
typed readback implementation can borrow a presentation lease without detaching
its ownership; the test keeps that lease until copy completion and consumes
Renderer retirement afterward.
Half-float output comparison permits one half-float ULP at unity; it does not
qualify a display, original media, a different GPU provider, or sustained playback.

CUDA teardown is dependency ordered. A synchronization or release failure stops
all dependent destruction, retains the unproved native handles and their device,
driver-library and source-context lifetimes, and leaves the runtime owner count
unclosed. This exceptional quarantine is not reusable storage and cannot produce
a successful shutdown receipt. Fault-injected release-order tests cover failure
at each step; normal real-device tests separately require zero retained owners.
The synchronous CUDA driver completion call remains a foreign blocking boundary;
these ordering tests do not establish a driver-hang timeout guarantee.

CUDA transfer retirement consumes the retained FFmpeg source before publishing
zero retained transfers. Rust field destruction after the destructor body is
not sufficient ordering for this counter: the source can still execute native
release work. Other Viewer and Media owner counts remain independent barriers.

Shared direct native import acquires only its working output from the existing
exact-contract color-frame texture pool. Merely pooling an encoded RGB
intermediate still churned at the 128 MiB idle grant: one UHD Float32 texture
fits, but two do not. Fusing the semantic stages removes that intermediate
without changing color precision, materialization extent, pool budget or native
source completion ownership. The real CUDA import regression checks exactly one
working acquisition and no intermediate return, alongside GPU output readback
and zero retained native owners. The general Viewer admission estimate remains
a conservative two-pass upper bound for backend compatibility.

A failed CUDA cleanup also poisons subsequent transfer admission in that
adapter's existing lifecycle. Rejected requests acquire no additional native
owner, while quarantined owners remain counted. This prevents repeated failed
cleanups from growing unbounded quarantined residency. The fault-injected
lifecycle regression checks both rejection and the retained owner count;
normal GPU execution and zero-owner retirement are tested separately.

CUDA HAL callbacks release only a deferred owner. The final reference transfers
the entire native allocation, including its retained FFmpeg source, to the
release worker; partial-open and pending-wait abandonment use the same owner.
The shared direct-input layer does not add a second queue-callback source retain
for these buffers. Native transfer counts remain live through actual destruction.
Admission rejects replacements with typed Backpressure while destruction is
pending, so deferred release cannot create an additional allocation pool outside
existing frame grants. Closing admission retains late release senders, drains
all admitted owners and joins the worker before Viewer emits a receipt. A panic,
failed release or abandoned retirement cannot establish successful closure.
Moving destruction off the callback stack does not prove bounded foreign-driver
execution or identify the cause of every observed playback stall.

Ordinary Headless completion keeps native import admission open, but it does not
equate wgpu submission completion with platform-owner destruction. After the
completed candidate is dropped, the production runtime waits on the release
worker's condition notification and the direct-texture queue callback, using the
same absolute GPU completion deadline. A nonzero owner count at that deadline is
returned as `NativeReleaseDeadlineExceeded`; it cannot be serialized as a zero
residency receipt. This applies to the CUDA buffer bridge and Linux direct-texture
adapters such as VA-API. Full Viewer retirement remains the separate consuming
operation that closes admission and joins the worker.


### CPU materialization admission follows executed nodes

The canonical prepared visual closure exposes both its complete CPU estimate
and the estimate for CPU children with an unrendered root. Both use the same
checked output/scratch accounting. Preview's semantic executor materializes
nested CPU nodes but returns root elements for later backend selection, so it
admits the child estimate there. A GPU root consumes the existing Viewer GPU
grant; it must not also reserve hypothetical CPU root canvases. This matters
at UHD, where a conservative five-canvas Float32 CPU root exceeds 512 MiB even
though the GPU route never allocates those CPU canvases.

The complete CPU estimate remains attached to the single resolved evaluation.
Actual inline CPU root execution and background CPU fallback admit that estimate
before allocating pixels. The fallback request also carries the admitting
owner's CPU working-set grant, which the worker installs instead of retaining
an unbounded default. CPU adaptation of cached working frames retains the same
conservative complete estimate and existing cache residency contracts.
CPU child and root limits, retained-scratch limits, and GPU budgets are unchanged.

### Resource path execution admission

Prepared visual programs continue to consume the shared compiled effect graph.
Native resource paths are resolved by effect preparation; a foreign-platform or
ownerless LUT reports unavailable author intent before local filesystem access.
The renderer adds no second resource interpretation or fallback.

## Float upload and completed readback admission

Every Float32 CPU upload plan borrows its retained payload and uses the canonical
Effects storage validator with its actual extent and alpha representation. RGBA8
packing retains its separate byte contract. Upload admission adds one raster scan
but no raster allocation or copy. It does not expand the compositor's explicitly
normalized straight-compatible consumer support.

Heterogeneous GPU continuation readback validates complete Float32 output in the
existing scalar-to-pixel collection pass before publishing a CPU working frame.
It preserves the output handle's actual alpha representation. A completed image
with nonfinite values or invalid alpha/extent returns `FrameContract` and releases
its completed resources for reuse. It does not poison a healthy GPU runtime.
CPU storage allocation failure returns `ReadbackAllocationUnavailable` as a
resource refusal, also releasing the proven-completed healthy GPU resources.
Unproved submission completion and map/transport failures retain their existing
resource-failure handling. Pure upload regressions require no adapter; the ignored
overflow/recovery gate must be explicitly run on a real GPU. Neither source review
nor ignored tests constitute hardware or performance qualification.
# Upload-only effect continuation

A complete CPU effect graph enters Viewer through the existing heterogeneous
continuation with one uploaded Float32 graph-output texture and no GPU effect
dispatch. Recording validates the exact graph, generation, extent, color space,
transfer token chain and resource grant. Queue completion proves the upload;
CPU completion alone cannot publish the frame. Upload and optional readback
retain the usual cleanup and device failure contracts.


### Lazy adjustment Mix pipeline

Exact Adjustment Mix owns a separate shader module and a `OnceLock` pipeline
inside the same `GpuFrameCompositor`. Ordinary composition and opaque Normal
Over compile the ordinary module without the Mix integer types, functions or
dynamic branch. A typed `Mix` pass creates its pipeline once on first use;
explicit `Blend` selects the existing ordinary pipeline. The canonical inline
Adjustment path first materializes its actual compiled point-effect result
through the existing ordinary point-pass executor, then applies this same
two-input exact Mix. The one processed texture is reused within a recorded
composite segment and retained by the same frame table until command owners
release it. It is never a dummy texture or an approximate recomputation. Both use the same
texture bindings, uniform pages, output allocation and scheduled recorder.
The exact Mix function body, signed-zero identity and public pixel contract
are unchanged. The Mix shader reads only the shared uniform's first opacity
member and loads corresponding texels; it does not run effects or transforms.

First-use Mix module/pipeline creation is a cold cost and remains observable.
The pipeline lives until its owning compositor is dropped. Driver/compiler
allocation, register use and possible shader-local spills are not an exact
texture resource ledger and still require actual platform qualification.
Both Viewer and export visual-node active-working-set estimators charge the
new processed raster before GPU recording, conservatively one per admitted
inline Mix layer across segment boundaries. Existing budget caps are unchanged.
This known texture demand does not claim complete driver/physical RSS.

Performance reports must compare ordinary Over before and after first Mix,
measure cold creation separately, and measure common and adversarial Mix.
This source separation does not establish any throughput or frame-budget PASS.

Identity Mix and zero-opacity layers are removed by the same composite footprint
planner before processed-target allocation or pipeline initialization. Explicit
Blend, including an identity effect with Normal Over, still records its pass.
The required processed binding is checked with a structured compositor error;
it never creates a new production panic boundary. A full-canvas Adjustment
materializes every processed texel before scheduled Mix tiles read it. Its
preserved-region set is empty; ordinary scissored copies remain unchanged.
On recording refusal, the same local/table/encoder owners retain or drop their
wgpu handles. This adds no automatic early return to the resource pool, detached
task, CPU DSP replay or per-pixel Rust callback. Native GPU shader preemption is
not claimed: execution and cancellation keep the existing submission owner.

Every public compositor request admits each opacity as a finite Float32 in
[0, 1] before inactive/identity elimination, capability checks and resource
creation. This includes the two-input Adjustment pass's existing descriptor
validation request. Refusal reports the original bits; no compatibility clamp
or substituted endpoint is introduced. Negative zero remains a valid exact
zero endpoint. The dedicated exact Mix decoder therefore receives only
normalized finite amount bits through these public execution routes.

### Shader compiler and platform qualification

Windows MSVC x64 distributes wgpu's supported static DXC and uses its `Auto`
compiler selection. Deployment qualification must exercise that ordinary
selection from the shipped binary without an external Windows SDK compiler
path. The fixed integer Mix shader needs a compiler supporting its legal WGSL
lowering; the legacy FXC dynamic local-array limitation is not addressed with
an alternate pixel law or a retry after pipeline failure. Naga type validation
and an explicit development DXC run are separate evidence from this deployment
gate. Other targets, including Windows ARM, Metal and Vulkan, require their
own compiler/device qualification. Compiler provenance and redistributed
licenses belong to the packaged dependency receipt. None of these compiler
gates establishes realtime throughput or complete driver memory accounting.


## Idle Viewer device progress

Window and Headless share the same bounded device progress owner. An idle
command-receive timeout drives already-ready callbacks through nonblocking
`Device::poll(PollType::Poll)`. It cannot wait for the latest untracked GPU work:
native input recording may submit a prefix before the exact Viewer command is
committed, and an idle latest-submission wait would block that command's receipt.
Command receipt retains its existing bounded cadence; tracked submissions,
renderer cleanup and consuming device retirement retain their real fence waits.
An idle poll failure terminalizes the same device generation and rejects new
permits. Queue-dispatch and fence-poll host timings are diagnostics, never GPU
execution timestamps or semantic presentation authority.

### Interactive scopes backend preparation

Window asks the existing Renderer owner whether the exact Program, monitor,
scopes and native input backend contract is prepared before gating on submitted
cleanup owners. This read-only match creates no frame, clears no resources and
loans no cache. A warm match uses ordinary queue-ordered recording while the
bounded submission owners retain their physical output leases and real GPU
completion obligations. A cache miss still waits for prior submissions to
complete before asynchronous preparation may clear and loan the same caches.
Presentation tickets, deadlines, resource grants and color semantics are unchanged.

Visible scopes extend the existing bounded Viewer preparation job with the exact waveform mode. The same owner loans its Program cache and scope runtime together; hidden scopes compile nothing. The worker creates only device pipelines. Frame count buffers, textures, input surfaces, candidate identities, commands and publication remain on the production recording path. Luma and RGB Parade pipelines remain tied to this device and survive ordinary frame invalidation. A mode change requires its own preparation result; a previous mode result cannot authorize it. Consuming retirement joins the same worker and retains both caches. Native input preparation uses the same worker after the exact candidate exposes its decoded-source contract. The existing import validator derives source/working descriptors without frame IDs; only these descriptors, the input transform, the original input cache and its physical shader layout cross the worker boundary. CVPixelBuffer/IOSurface, platform adapters, frame resources and presentation tickets stay on the recording path. The import backend has no local input cache during the loan and rejects recording until that same cache returns. Warm native input readiness comes from the original owner caches: the canonical shader request, static pipeline, concrete backend objects and fused input pipeline must all remain resident. The input planner and inspection share one semantic contract builder; inspection extracts nothing, mutates no LRU state and allocates no frame. The last preparation job is only request deduplication, not a cache inventory: preparing another source contract does not make an existing physical pipeline cold. A loan, eviction or rebuilt device cache fails the query closed and requires the existing bounded preparation job. Monitor/calibration preparation is not covered by this seam yet.

The Window retains one current candidate locally while its caches are pending, including the original opaque presentation ticket, Broker lease and media guards. The existing Preview owner resumes it only for the same generation, complete intent and identical ticket; preparation never replaces a demand or extends its deadline. Ticketless successors remain in the existing bounded staging horizon.
