# Preview and Viewer Runtime

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-app preview adapters / mondrian-renderer. Related architecture: [playback-engine](../architecture/playback-engine.md), [display-management](../architecture/display-management.md), [timeline-render-cache](../architecture/timeline-render-cache.md).

## Vocabulary

### Preview Frame Store

The bounded runtime store and physical allocation ledger for decoded Preview payloads, including CPU pixels or opaque native decoder resources, UI-independent final Preview rasters, failure memory, and the explicitly pinned current/stale Preview raster. Each newly admitted Broker attempt owns one move-only work lease; repeated evaluation first performs an atomic same-key, same-reservation-scope bind and therefore cannot request a second charge for an already queued or in-flight producer. Successful decode consumes its lease into one cloneable frame-allocation lease carried by every external frame owner, while the cache payload itself remains lease-free. Optional cache residency is trim-responsive. Exact current-frame execution has a separate untrimmed machine-class per-demand grant through a bounded multi-key LRU overflow, while the component-wise maximum of optional and per-demand limits is the global aggregate hard grant across all physical owners; neither is an unbounded oversize exception. Demand-scoped protection leases count each allocation once for their typed demand and keep exact inputs alive through asynchronous visual/GPU candidate execution. The ledger aggregates every queued, in-flight, completed-but-unconsumed, Store-owned, protected, and externally retained allocation by entry, host-byte, and decoder-resource-unit charge. Decoded-media identity contains a complete source fingerprint, physical video stream, exact source time, geometry, and complete output/color contract; incomplete revision evidence cannot enter residency, and a new Authoring Session clears Store ownership before durable IDs can be reused. After stopped transport has a registered GPU Viewer output proved for its exact Preview generation and all work is quiescent, Store-owned media may be released independently of that output and failure memory; external/in-flight leases remain charged until their real owners drop. Widget payloads are constructed only by the final Window Presentation Adapter and are never cache state.
_Avoid_: Semantic-key counters as physical ownership, one shared lease for duplicate attempts, entry-count-only cache, treating zero-host-byte native surfaces as free, trim shrinking the current correctness grant, unbounded oversize pins, clearing external work by reconciliation, clearing media before final output is usable, retaining an idle hardware surface pool, retaining `ViewerFrameImage` in the Store

### Playback Preview Pump

The UI-independent App Module coordinator that samples one pending Frame Demand and current transport activity, applies bounded preview-work completions and expirations, submits their exact terminal Frame Deliveries, then observes video preroll bound to a freshly captured exact active Frame Demand in that order.
_Avoid_: Window-owned result policy, Headless-only orchestration, separately sampled demand identities for completion and expiration

### Headless Realtime Playback Session

Startup failures retain the exact Preview and GPU inventory outside constructor/binder unwind boundaries until consuming shutdown. Partial GPU inventory records whether a Renderer was actually created; complete Adapters retain their whole lifecycle envelope. Endurance stores an owning failure before propagating its error and returns an independent Startup terminal receipt under the same absolute Preview → GPU → optional Waveform → App deadline. Failed startup cannot become qualified playback even when cleanup is clean. Waveform now prepares an unpublished complete owner before installing its SourceCache and analysis worker; its owning startup Interface retains the exact Prepared, SourceCache, or AnalysisWorker stage and reuses normal consuming shutdown. SourceCache prepares non-worker state before constructing its concrete decoder and never calls erased initialization hooks after that decoder returns. Normal Waveform qualification still requires one started/joined analysis worker; a partial startup receipt is not a normal-runtime receipt. Preview now prepares a complete unpublished Runtime and installs native owners in place; its owning failure Interface returns exact per-owner construction states and reuses the normal consuming shutdown under the caller's original deadline. Headless, Golden and performance callers retain partial and complete Preview owners exclusively. Partial schema-1 receipts bind individual worker outcomes to the unchanged normal schema-4 aggregate and are serialized separately from normal qualification receipts. Any in-progress native factory that unwinds without returning its inventory remains explicitly unverified; opaque panic payload abandonment also fails closure. Preview schema-4 shutdown requires the real visual-dependency observer join and complete callback-owner receipt in addition to existing workers and cache evidence.

The validation/test-only App composition that permanently pairs one production Preview Runtime with the exact Headless GPU Adapter/device generation supplying its completion waker and hardware-decode admission. Each declared realtime observation opens one fresh private driver/native-scheduling residency, executes the sole Clock advance, Preview pump, exact candidate reconciliation, bounded successor/lookahead, and revision/deadline wait ordering, then closes and resets that residency before settled work or owner shutdown; production A/V intervals additionally pump Audio before Clock, while video-only intervals do not fabricate an Audio stage. It distinguishes queue-visible publication from callback retirement and permits at most one same-turn reconciliation after a completion drain. Within admitted realtime intervals and terminal-opportunity closure, performance and endurance owners may observe facts but cannot reconstruct the driver state machine; settled/preflight helpers remain separate bounded phases over the shared candidate primitives.
_Avoid_: Perf-only playback loop, separately paired Preview/GPU generations, native playback priority outside an active coordinator window, callback completion treated as visibility, demand identity reduced to a frame number, or qualification counters mutating execution order

### Preview Execution Coordinator

The UI-independent App Module that atomically binds complete Viewer intent to one media generation, pending state, executed presentation quality, monotonic candidate identity, and the currently registered output together with the generation that proved it exact. A retained output from an older generation remains stale until full output-key resolution or a new presentation proves it under the active generation. Window and Headless presentation are Adapters over its opaque GPU execution contract; neither may reconstruct candidate/cache lifecycle.
_Avoid_: Window-owned candidate counter, separate Headless output identity, UI-owned generation/pending booleans, treating retained stale output as current after generation rotation, cache hit inferred from texture presence alone

### Preview Output Unavailability

The typed terminal contract carried unchanged from Timeline and media resolution through CPU/GPU execution, final presentation, Window/Headless Adapters, and evidence. It separates expected `NoContent`, fail-closed dependency or correctness `Blocked`, and admitted execution `Failed`, and always names the owning production stage; diagnostic text is never classification authority.
_Avoid_: Unit `Unavailable`, error string parsing, missing dependency reported as empty Timeline, execution failure reported as loading, stale-frame reuse across a terminal unavailable result

### Preview Viewer Plan

The UI-independent resolved element representation and pure lowering Module that owns stable cache identity, aggregate presentation quality and decode provenance, deferred-composite detection, and renderer GPU-layer admission. Window and Headless Adapters consume the same result and blocker semantics.
_Avoid_: Window-owned plan hashing, Headless-specific lowering, cache identity derived from rendered pixels, presentation side effects during lowering

### Timeline Render Cache

: The independently bounded persistent Module for complete post-Effect/post-composite working-linear frames. Its v2 content address accepts only one opaque **Resolved Visual Cache Identity** plus exact extent, physical lossless RGBA32F format, and straight-coverage alpha; no caller can partially assemble semantic digest fields. One worker owns bounded lookup/publication queues, lossless compression, checksummed validation, durable atomic publication and local disk LRU. Preview retains at most one verified hit and re-enters the ordinary Viewer output/monitor stages; Busy/Miss/failure renders normally. Export use is forbidden without an explicit immutable quality policy.

### Resolved Visual Cache Identity

: The versioned, provider-independent identity of one fully materialized Prepared Visual frame. Renderer owns the semantic envelope (exact time and authored/execution raster, working space, engine, and render-semantics epoch); exhaustive source Adapters bind ordered resolved layers, transforms, opacity/blend, compiled Effect identity/frame seed, generated sources, recursive nested frames, and exact media revision/sample/interpretation. CPU RGBA, compact CPU YUV, and native decoder surfaces normalize to the same Full source semantics, while reduced/proxy quality remains distinct. Program Output, authored Preview codec, monitor/ICC, Scopes, warning overlays, scheduling generations, provider/backend, handles, diagnostics, and conservative author revisions are excluded because they do not shape cached working pixels.
_Avoid_: Optional fingerprint builders, Rust `Hash` bytes as a persistent protocol, Program Output in a pre-output artifact key, backend-specific cache misses, raw digest construction outside Store parsing

_Avoid_: UI raster as persistent cache, frame-number-only key, filesystem/compression on the playback thread, GPU readback on every realtime frame, global invalidation, cache hit as implicit Export substitution

### Preview CPU Execution

The UI-independent App Module that prepares source frames into working-linear inputs, composites one Preview Viewer Plan through renderer semantics, and applies the Program Output plus monitor adaptation for a final CPU raster. It returns pixels, complete color/composite facts, and stage durations; presentation Adapters only project those facts.
The presentation-only boundary retains Program Output descriptor/diagnostics but consumes its uniquely owned Float32 pixels through monitor adaptation, so the two exact OCIO stages use one float raster and quantize once. The retained Program Output API remains separate for scopes and other consumers that need those pixels.
_Avoid_: Calling Window diagnostics from execution, Headless-specific color math, discarded input-transform evidence, Widget raster types in the execution result, retaining unused Program Output pixels, flatten/repack copies between OCIO stages

### Preview Media Task

The UI-independent App Module that consumes admitted Preview media jobs, runs the concrete FFmpeg Preview Adapter, observes Broker cancellation at cooperative and blocking-I/O checkpoints, publishes one structured terminal result with the media Adapter's first-observation fact, and performs bounded worker shutdown. Window and Headless Adapters consume the same task semantics and may not reconstruct a second decode loop.
_Avoid_: Window-owned codec worker, Headless-only decoder, cancellation inferred after codec return, task success cached after cancellation

### Preview Media Source Resolution

The UI-independent App Module that turns one immutable asset record plus complete Viewer color, Alpha, proxy, geometry, and hardware-admission intent into exactly one canonical media key, one explicit color rejection, or one structured unavailable outcome. Proxy generation is returned as an intent; library lookup, dispatch, metrics, and presentation remain Adapter concerns.
_Avoid_: Window-built decode key, Headless-specific source interpretation, silent missing-file `None`, proxy side effects during semantic resolution, output scale encoded into a native-source decode key

### Preview Timeline Execution

The UI-independent App materialization Module that consumes the renderer's canonical Prepared Visual Frame Closure plus typed media/title outcomes, resolves only its typed node/binding addresses, composites child working outputs, and returns a ready Viewer plan with mandatory cache identity plus ordered execution facts. Its read-only media-demand collection iterates the same prepared nodes for prefetch, preroll, and input-color evidence. Nested time projection, cycle/depth, child canvas/color context, Transition side, temporal membership, and instance paths are renderer closure semantics rather than App decisions.
_Avoid_: App-owned recursive interpretation, Window-owned recursion, Headless-specific evaluator, scheduler-specific nested walker, child raster inherited from the parent, optional cache identity on a ready plan, diagnostics callbacks inside execution

### Preview Production Runtime

The UI-independent App composition root that binds the Frame Work Broker, Preview media workers, Frame Store, execution coordinator, Timeline/Viewer evaluation, result pump, evidence, and final application presentation arbitration. Its generic output payload is opaque: Window and Headless Adapters register their own usable GPU output while sharing generation, cache identity, pending state, stale scope, CPU raster, cancellation, and Frame Delivery semantics.
_Avoid_: `WindowPreviewAdapter` as the Headless composition root, Window-owned result pumping or cache policy, a second Headless scheduler, Widget payloads in production state, production decode residency hidden in thread-local state

### Prepared Viewer Successor

The capacity-one, ticketless result of evaluating the exact immediate running successor under one Playback Epoch, quality revision, frame coordinate, active Preview generation, and complete Viewer output identity. Transport intent and pixel identity are independent: identical adjacent pixels retain an already-visible alias proof, a different ordinary GPU output owns a separate physical lease, and an empty Program retains an explicit transparent proof. The prepared slot cannot become visible, consume a future Frame Demand, extend a deadline, or survive generation rotation; only an exact current-coordinate request may promote it. One UI-independent physical-publication Module owns the capacity-one current/prepared slots, exact submission identity and move-only leases; Window and Headless attach different artifacts but cannot reinterpret promotion or retirement. Device-generation failure, accepted non-GPU output, presentation-geometry change, or semantic/physical disagreement drains every affected physical owner and clears its exact semantic artifact before reevaluation. An already-visible alias may bind completion to the frame-boundary observation because no pixel replacement occurs; every distinct output is timestamped only at its real visibility commit.
_Avoid_: keying preparation by output hash alone, attaching the current demand to successor work, publishing the successor early, sharing one move-only lease between two physical slots, promoting after seek/quality change, calling decode/cache readiness a presentation, backdating a replacement-buffer commit

### Preview Work Watch

The UI-independent, payload-free monotonic revision and bounded-wait seam advanced after a Preview media, visual, title, or external-dependency result becomes pollable, or after an asynchronous coordination barrier changes from blocking to actionable. Worker terminal-health transitions use the same progress edge so a producer exit cannot strand Pending work. Window maps it to a coalesced native-loop wake; Headless waits on the same revision edge while retaining Clock Master tick and presentation-deadline bounds. Typed result channels, coordination state, health state, and the bounded Preview pump remain the sole payload, retry, freshness, and terminal authority; the watch itself proves none of them.
The watch owns bounded callback registration and retirement independently of payload workers. Native invocation stays synchronous outside ownership locks; one lazy worker owns final callback destruction, with eight total retained/in-flight/actively-retiring registrations. Rejected registration returns caller ownership. Caught opaque panic payloads and failed registrations are explicitly abandoned, never destroyed on an unwinding producer. Shutdown closes admission before joining producers, retains the original deadline and immutable terminal receipt, and rejects consuming reentry/concurrency without inventing closure. Preview schema 4 requires the raw schema-1 callback receipt, including explicit nullable fields, even when no callback was installed. Dependency observer termination stores unhealthy before publishing its terminal hint.
_Avoid_: EventBus as a completion queue, one native event per completed payload, notification as Frame Delivery evidence, blind fixed-interval polling, unbounded Headless wait, callback failure hidden by a clean worker join, per-callback retirement threads, omitted nullable receipt fields interpreted as clean defaults

### Viewer GPU Startup Owner

The App-owned partial generation guard installed when the sole GPU progress worker starts, before Window/Headless construction can fail. It retains device/queue and any constructed Renderer while UI resources stay on the main thread. Abandonment transfers the actual partial inventory to the existing progress retirement domain; activation moves the complete pair once and releases the guard's residual GPU handles. Window native decode authority is published only after complete session assembly. This ownership contract alone does not prove bounded cleanup or preserve a terminal receipt through a failed campaign return.
_Avoid_: guard creation after a caller's fallible setup, starting a dummy Renderer for same-device window replacement, publishing partial native decode authority, keeping device clones in an activated long-lived guard, equating asynchronous Drop with joined-worker qualification

### Window Preview Adapter

The shallow `app_ui::preview` Adapter that constructs a renderer-registered external-texture Widget payload, converts `PreviewRasterFrame` to `ViewerFrameImage` without copying pixels, and projects immutable diagnostics into panel models. It owns no worker, generation, scheduling, cache, output-selection, color, or transport policy.
_Avoid_: Redraw-local output priority, Widget types in `app::preview_runtime`, UI transport mutation, stale reuse across sequence/display/geometry identity

### Viewer GPU Preview Runtime

The device-scoped owner of native video import, working-linear compositing, spatial processing, display output, calibration, and current external-texture presentation resources for Viewer execution.
_Avoid_: Window-owned GPU grab bag, separate headless rendering semantics

### Decoded Video Surface Contract

The Media-owned physical descriptor for decoded CPU/native surfaces: RGB or YCbCr, chroma subsampling, plane/packing layout, numeric encoding and alignment, component bit depth, alpha, and native-payload eligibility. FFmpeg and platform Adapters lower their concrete formats into this vocabulary; Renderer validation, working-set estimation, and native YUV/RGB planning consume it without redefining the matrix. A modeled format is not support: one device-scoped Renderer generation must publish an exact `(native handle kind, surface format, ZeroCopy or GpuBridgeCopy)` route before App may request GPU residency. Subsampled YCbCr requires explicit chroma siting; 4:4:4 may leave it unspecified. Native encoded-RGB materialization uses the product RGBA32F decision before OCIO so 12/16-bit YUV, float RGB, alpha, undershoot, and overshoot never pass through RGBA16F.
_Avoid_: Cartesian product of separate handle/format lists, backend-independent preferred surface list, P010 relabeled as 12/16-bit, unspecified subsampled chroma, descriptor existence presented as platform execution, high-bit source staged through RGBA16F

### Renderer-Qualified Decoder Device Root

The immutable FFmpeg hardware-device root constructed over the exact native device owned by one Renderer generation. App installs it into the Preview worker-family pool before publishing GPU-resident decode admission; codec Sessions receive only FFmpeg reference-counted leases. Replacement advances pool and Preview generations, rejects reuse of old Sessions, cancels old decode bindings, and removes old decoder-resource cache entries without revoking in-flight native leases.
_Avoid_: Adapter index as exact device proof, separately-created decoder graphics device, Renderer handle in a decode request, old-device result admitted as cache-only, revoking a native lease before GPU completion

### Viewer GPU Output Health

The UI-independent policy that maps one typed presentation-attempt outcome plus renderer stage facts into the canonical Waiting, Blocked, Failed, Rejected, Degraded, or Ready status and cumulative counts. Window telemetry, Headless gates, performance smoke, and the budget CLI consume this single classifier and report schema.
_Avoid_: Window-local Ready rules, duplicated health enums, treating texture registration without presentation/native-boundary proof as Ready

### Viewer Execution Retirement

The consuming Renderer transition that closes CPU-YUV upload admission and
retains its actual worker JoinHandle, native-copy residency, and GPU resources
behind a poll-only owner. A cached terminal receipt proves the actual worker
join and native-copy release, not the App submission lifecycle or whole-device
queue barrier. Joined panic permits safe release but fails qualification. App
progress carries the receipt through envelope release and final worker join;
normal channel drain, unknown/timed-out retirement, and explicitly unconstructed
runtime inventory are distinct. Native-window replacement transfers this same
generation without creating a temporary worker.
_Avoid_: Queue idle as worker termination, bool-only retirement evidence,
detached upload worker, new generic reaper, UI-thread join

### Viewer GPU Output Residency

The UI-independent projection of declared Preview layers or completed renderer execution into typed decode, input-transform, working-residency, zero/low-copy, upload/readback, native bridge-copy count, and native-import evidence. Planned and executed residency are distinct; one immutable, device-scoped Renderer import-support snapshot—including exact handle/format routes and an explicit `ZeroCopy` or `GpuBridgeCopy` transfer mode—is shared with hardware-decode admission for the lifetime of a Renderer/Window Session. Media proves the exact decoded surface family and sampling facts; only the Renderer instance that owns the active Adapter/Device may prove import support. Zero-copy proves no CPU transfer and no decoder-surface pixel copy; it does not erase the deliberate YUV/RGB-to-encoded-RGBA32F or OCIO working-texture stages. Every direct Adapter retains the Media surface lease until a GPU completion terminal proves the final read.
_Avoid_: Planned zero-copy success, Cartesian inference from aggregate capabilities, OS-name or device-less capability probes as execution evidence, independently probing a second graphics device, per-frame capability re-probe, mixing capability generations inside one frame record, dropping the Media lease at queue submission

## Relationships

- `app::preview_scheduler_policy` is the sole application policy for Frame Demand deadline classification, executed decode quality, frame-local hardware recovery signals, bounded playback prefetch depth, scrub-locality/latency adaptation, and the consecutive-late decode-pressure guard. The production Adapter supplies one explicit monotonic observation instant per scrub request; UI code cannot own adaptation thresholds or sample time internally. These local guards may alter decode strategy or suppress speculative/duplicate work but cannot enter Playback Transport `Recovering`, change Clock Master, mutate authored quality, or accept an inexact settled frame. Preview UI Adapters consume these decisions and increment diagnostics but cannot reconstruct hardware fallback or redefine `Ready`, `Degraded`, or `Late`.

- The **Playback Preview Pump** samples the still-pending Frame Demand identity once per runtime turn. A Preview Adapter reports execution facts against that sample but cannot apply Frame Deliveries or mutate Transport State; Window and Headless consumers receive the same pump outcome.

- The **Playback Preview Pump** applies terminal Frame Deliveries before observing video preroll. A delivery that ends or replaces a demand cannot be followed in the same turn by readiness attributed to that superseded demand. A presentable Priming delivery deliberately leaves its active demand available as the exact identity of the independent future-lookahead condition even though its Presentation Ticket has been consumed.

- If independent bounded completion sources report the same terminal authority in one pump turn, the first accepted fact consumes it and later losing facts are retired before Playback Evidence; an expected internal race is not a rejected terminal observation.

- An active Playback Quality Policy's temporary `Full`/`Half`/`Quarter` scale multiplies the user-authored preview scale at every Preview Adapter boundary; paused/stopped still-frame work returns to the authored scale. It changes output extent only and never changes proxy/original selection or color interpretation.

- Preview scale normalization has one application-layer owner shared by author mutation, Window execution, and Headless execution; UI formatting cannot introduce a parallel clamp or invalid-value fallback.

- Native-video playback admission has one application-layer snapshot for request, device selector, surface-format support, and blocker facts. Window, Headless, and Preview diagnostics project that snapshot and cannot maintain independent admission booleans or downgrade rules.

- Decode execution provenance lives on the decoded frame and survives the session-local playback ring, prefetch, and Preview Frame Store reuse. Acceptance coverage counts only provenance attached to Viewer candidates that complete through the headless GPU Presentation Adapter; aggregate prefetch diagnostics cannot satisfy it.

- A **Preview Frame Store** admits and evicts decoded payloads by entry count, host bytes, and opaque decoder-resource units. Every Broker submission attempt is independently charged by a move-only work lease, including duplicate semantic keys; successful measured admission preserves the same allocation identity as a cloneable frame lease. One typed current demand may not exceed its untrimmed exact working-set grant, multiple demands may not exceed the global aggregate hard grant, and protection or actual-charge rejection remains a resource blocker rather than terminal source-failure memory. Renderer import tables, bridges, output textures, and presentation resources remain outside it and require their own evidence.

- Playback prefetch and preroll use one canonical near-to-far future-media prefix planner and their frame-rate-derived window only as a temporal ceiling. Every media-bearing frame is one complete prepared visual dependency closure; blank frames do not break the prefix, while an invalid dependency, terminal failure, or capacity boundary forms a frontier that farther work cannot bypass. The Store projects typed speculative headroom from its authoritative physical ledger after accounting for outstanding/external ownership and the Store-exclusive LRU that may be released. While consuming that projection, the App retains short-lived allocation leases for every accepted nearer resident key, counts pending work once, and admits missing keys in deterministic order; therefore a farther Prefetch cannot evict a nearer accepted resident or masquerade as an available complete frame. One partial frontier may be warmed without advancing availability. The real Store admission remains authoritative and can never inflate policy to reach a fixed frame count.

- A stopped **Preview Production Runtime** may release Store-owned media residency only when its Broker and execution intent are quiescent and a registered GPU Viewer output is exact for the active generation. Acceptance of that release additionally waits for every decode worker to publish `Idle`, zero active helpers, and launch-to-post-reap terminal accounting; a fixed sleep is never retirement evidence. The GPU output, any Viewer stale pin, and failure memory survive; external frame/work leases retire only through RAII. Active Playback, pending still work, or an old-generation output must fail closed. CPU raster presentation retains media until it gains an equivalent generation-proved reuse seam; it must not invoke the GPU-only release rule optimistically.

- Exact Preview output reuse is bound at least to Sequence revision, Author Generation, playback epoch or stopped frame, output extent, seek intent, display contract generation, and the exact resolved Project engine plus Sequence program color context. A change in any of those facts requires re-evaluation before an old output can become current. Process-global OCIO reload generation is operational evidence, not semantic cache identity.

- `app::preview_media_frame` owns decoded Preview payload residency, lazy CPU working adaptation, frame-local quality/provenance, sampled versus logical geometry, and exact host/decoder reservations. Each frame contains exactly one closed residency payload—working CPU, source-domain CPU/GPU-capable, or native decoder surface—so empty and contradictory combinations are unrepresentable. `app::preview_media_task` constructs it from the concrete decode result; Widget and Window resource types cannot enter it.

- Renderer `PreparedVisualFrameClosure` is the only recursive visual
  interpretation for Preview and Export. `app::preview_timeline_execution`
  owns Preview materialization for Window and Headless consumers: it supplies
  typed media/title outcomes to prepared nodes, composites child working
  outputs, exposes media-demand collection over those same nodes, and records
  execution facts. It cannot duplicate nested time/cycle/depth, child sizing
  or color-context binding, Transition/temporal membership, or instance-path
  identity; Adapters cannot duplicate either the closure or materializer.

- `renderer::BasicTitleRasterizer` is the shared Basic Title generation Interface for Preview and Export. Sequence resolution plus the persisted total title-safe margin define layout; exact face resolution/shaping and bounded raster caching remain Session-owned. Preview schedules this work on its bounded title worker, while Export reuses one raster Session for the complete job and nested closure.

- **Preview Output Unavailability** is exhaustive at every production output boundary: absence of an active output target is `NoContent`; unresolved dependencies and invalid display/color contracts are `Blocked`; an admitted decode, composite, color, or packaging execution error is `Failed`. Empty active root and nested Sequences contribute exact transparent Program pixels rather than becoming unavailable. Any terminal unavailability clears current and pinned stale output; only `Pending` may reuse a same-scope prior frame.

- `app::preview_frame_store::PreviewFrameStoreAdapter` is the sole Frame Store policy Adapter inside `PreviewProductionRuntime`, over the playback-owned generic Store. Window and Headless specializations share it; `app_ui` cannot own another cache or residency policy.

- `app::preview_raster_frame` owns the validated RGBA8 extent, encoded color identity, exact byte reservation, and stable resource key for a final CPU Preview raster. Cache and stale-reuse paths retain that application contract; the Window Presentation Adapter performs the only conversion to `ViewerFrameImage`, sharing the pixel allocation rather than copying it.

- `app::preview_viewer_plan` owns the **Preview Viewer Plan** representation, stable semantic output identity, independent cross-call reuse admission, frame-local quality/provenance aggregation, and GPU lowering. It is semantically pure and UI-independent; its only mutable input is the caller-owned **Effect Execution Session** used for bounded lowering memoization. Window and Headless Adapters cannot rebuild these rules. Frame-seeded graphs include the seed in semantic identity; an `Uncacheable` graph still receives a mandatory per-attempt identity but bypasses cross-call cache/pending reuse and is bound to a fresh execution nonce.

- `app::preview_cpu_execution` owns **Preview CPU Execution** for both nested working-linear output and final CPU raster output. Its result retains input/output/monitor color facts, composite diagnostics, and execution durations; Window and Headless Adapters may record or assert those facts but cannot execute alternate color/composite rules.

- A **Viewer GPU Preview Runtime** owns GPU execution resources independently of a Window; production Window and headless validation must adapt the same execution lifetime and must not duplicate color or compositing interpretation.

- A renderer-owned **GPU Visual Frame Module** is the only homogeneous GPU compositor for resolved working media, typed RGB DataTextures, procedural sources, adjustments, Cross Dissolve, and GPU-resident nested outputs. Export selects it only after the complete prepared frame closure proves homogeneous GPU Effect plans and no temporal or heterogeneous payload. Child outputs remain `GpuColorFrameHandle` values in the shared frame table, and cross-working-space nesting executes one explicit stock-OCIO GPU transform. The generic root Program Output/encoder pipe reads back explicitly; a separately qualified Windows HEVC Main/Main10 route detaches the root texture, performs same-device D3D12 Video Processor RGBA-to-NV12/P010 conversion, and submits the FFmpeg-owned surface to in-process `hevc_d3d12va` with zero host readbacks/rawvideo writes/CPU uploads. That route is GPU-resident rather than literally zero-copy, is bounded by frozen source/surface grants and exact cross-queue barriers/fences, and rejects HLG, full-range PQ, static HDR metadata, active Legalizer/VBV, other codecs, and unsupported platforms. A pre-start blocker selects the complete generic route; any failure after the first GPU or resident submission is terminal and cannot trigger hidden whole-frame replay. The Module admits existing closure residency plus conservative upload/Effect/Transition/composite demand against an attempt-frozen byte-and-texture grant before each node records and returns high-water evidence. RGB DataTexture upload is exactly `NonColorData + DataTexture + Rgba32Float`, preserves extended numeric channels, and contributes zero input OCIO stages; Viewer and Export derive it only from the shared `PreparedSourceFrame` contract.

- A renderer-owned **Composite Execution Plan** is the sole spatial execution authority for one ordered GPU working composite. It projects source domains and fused Crop through affine placement into conservative Layer damage, removes empty contributions, copies the unchanged accumulator complement for later bounded Layers, and records deterministic full-canvas-coordinate tiles inside one render pass. Preview and Export consume the same plan and measured shaded/copy/pass/fusion evidence. Layer damage is relative to the current intra-frame accumulator; it cannot be presented as cross-frame temporal damage without an exact prior-output identity and retained-resource proof.

- A renderer-owned **CPU Visual Execution Module** is the deep Implementation behind the shared Timeline compositor Interface. Each Preview fallback or Export Session owns one lazy bounded worker pool, runtime SIMD selection, and grant-bounded Transition scratch through its `TimelineCompositeScratch`; Rayon's global pool is never an execution authority. Full-frame Normal blends and Cross Dissolve gain parallel Leverage while scalar per-pixel semantics preserve exact Locality. Opaque Dissolve has a separately qualified runtime-vectorized path, partial Alpha retains the canonical scalar coverage path, and Adjustment passes transfer the canvas allocation across the Effects Seam for in-place base reuse. Diagnostics prove parallel dispatch, SIMD pixels, scratch hits, and owned-base reuse; worker count or machine capability alone is not execution evidence.

- Window UI refresh has two non-interchangeable domains. Author, project, preferences, and workspace changes may refresh complete panel models; Preview candidate, registration, clearing, and Frame Delivery changes update only the Viewer/transport presentation projection. Neither domain may replace persistent shell-chrome Widget identities during an active Window Session; title, menu availability, and shortcut models update in place so hover, press, focus, pointer capture, and overlays remain UI-owned transient state.

- An **AudioDecodedSource** fills exact interleaved **Decoded Audio Source Windows** and may fail the whole block; it cannot publish a partial shifted block. `mondrian-audio` owns only a small aligned hot window, while the media Adapter owns fingerprinting, decode, weighted LRU residency, and failure memory.

- A product **Action** that performs no operation cannot report success. A Window Adapter may suppress a disabled Undo/Redo gesture by consulting current availability before dispatch; direct, Headless, scripted, and automation callers receive a typed **Action Not Executed** failure when the requested history direction has no entry.
