# Prepared Visual Execution

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-renderer. Related architecture: [render-pipeline](../architecture/render-pipeline.md), [gpu-native-renderer](../architecture/gpu-native-renderer.md).

## Vocabulary

### Color Frame Contract

The typed per-frame identity of extent, render-graph domain, color or working-space identity, sample encoding, CPU/GPU residency, and RGB/coverage alpha association. Public working frames carry straight or opaque coverage; premultiplied frames exist only inside an explicitly typed spatial operation and may not cross OCIO, effect, composite, display, or export seams.
Timeline compositing validates every Media/Transition endpoint against the exact Sequence working-space contract before optimization or pixels. A source-only identity may share immutable storage only after Effect execution admission and only when background, extent, opacity, blend, transform, domain, encoding, residency, alpha, and storage extent are all exact; execution evidence, not layer shape, proves that zero-copy route.
_Avoid_: Bare RGBA buffer, texture format as color identity, shader-only premultiplied flag, alpha inferred from codec or pixel values, relabeling one working space as another, inferred passthrough without execution evidence

### Float Coverage Algebra

The Effects-owned canonical Float32 policy used by source normalization, Effect joins and spatial operations, Timeline composition, Transitions, temporal interpolation, Viewer spatial filtering, and the GPU compositor. Normalized coverage and opacity have exactly one transparent identity: non-positive zero after clamping. Every positive Float32 value, including one 16-bit UNORM code, contributes continuously. Premultiplied-to-straight conversion and weighted interpolation canonicalize hidden RGB only when output coverage is exactly zero; scheduling and fast paths use the same predicate as pixel execution. WGSL mirrors this policy and is qualified against the independent CPU/f64 corpus on a real adapter.
_Avoid_: Epsilon used as semantic transparency, low opacity culled only by Preview planning, CPU/GPU threshold drift, hidden RGB retained at exact zero, scalar type used as an Alpha association

### GPU Working Float Policy

The Renderer-owned fail-closed Module that separates unbounded scene-linear project identity from transient RGBA16F/RGBA32F GPU storage. Viewer, Viewer spatial, the GPU Visual Frame Module, nested Export working transforms, and their active-resource estimates consume one immutable decision and verify actual working handles against it. RGBA16F requires an independently sealed end-to-end quality report, a same-device/same-suite report proving lower p95 GPU time and active bytes, and complete compositor, Effects, AlphaMask, heterogeneous, and Viewer/Export qualification; absent, mismatched, failed, or non-beneficial evidence selects RGBA32F. Current production remains RGBA32F because Effects GPU and heterogeneous execution are Float32-only. Program/monitor output carriers, encoded source textures, deliverable pipes, LUTs, DataTextures, AlphaMasks, and the lossless Render Cache retain separate typed formats.
_Avoid_: Memory pressure as permission to lower precision, Viewer and Export choosing independently, bytes-per-pixel constants detached from execution, encoded RGBA16F presented as working-path qualification, policy selection without actual-output verification

### Source Frame Preparation

The Renderer-owned Module that consumes one typed decoded CPU RGBA payload, its exact Alpha Interpretation, and one lowered preparation intent. It validates extent and encoded/linear/data identity, normalizes coverage once, and atomically produces either a color-managed source bound to one immutable input transform or a DataTexture working frame that preserves normalized numeric RGB(A) while executing zero OCIO stages. Preview and Export select the intent but cannot reinterpret the Media-owned payload contract. DataTexture requires proven CPU-addressable RGB sampling; YCbCr, native-surface, compact-YUV, and proxy paths fail closed until they can prove numeric-channel preservation.
_Avoid_: Preview and Export independently matching decoded float encoding, scalar type treated as proof of scene linearity, DataTexture treated as Rejected or assigned a color identity, YCbCr matrix conversion of technical channels, caller-selected source color replacing the decoded frame contract, Alpha normalization after OCIO

### Prepared Visual Schedule

An immutable execution index compiled from one exact Sequence Author Revision. It retains video Tracks in author order and indexes enabled Clip and visual Transition half-open placement intervals for exact Timeline Time queries. Preview and Export production Sessions reuse it by Sequence identity plus revision; dynamic Clip properties and effect graphs are still evaluated at the requested time after interval selection.
_Avoid_: Persisted placement authority, frame cache, stale-revision reuse, per-frame scan of every Clip, renderer-owned copy of Sequence semantics

### Prepared Visual Author Fingerprint

A versioned, domain-separated SHA-256 over the complete canonical author projection that can affect one Prepared Visual Program, including its Materialization Contract. It is a conservative equality guard paired with Sequence identity and revision: semantically irrelevant representation changes may invalidate reuse, but omitted pixel-, reachability-, canvas-, title-, Transition-, Effect-, or scheduling-affecting author state may never create a false hit. Copy-on-write allocation identity, cache residency, process generation, and runtime resources are excluded. Raw or deserialized snapshots and Program-cache misses recompute and compare it even when a caller reuses a Sequence ID/revision. A validated live Preview binding may reuse that proof only inside one exact Authoring Session and monotonic Author Generation, where each lookup still checks constant-time Sequence, revision, Effect Registry, Program, and residency identities. Frozen Export capture obtains the same conservative proof while stabilizing its selected range and Registry revision, then executes the frozen Program set without consulting a later live Registry. Serialization or fingerprint-version mismatch fails closed.
_Avoid_: Sequence revision alone as Program equality, truncated/diagnostic hash, pointer or allocation identity, fingerprint used as authoring transaction generation, optimistic partial-field hash

### Prepared Visual Program

The immutable per-Sequence production visual-execution capture for one exact Sequence Author Revision and Effect Definition Registry Revision. It composes one Prepared Visual Schedule with per-Clip resource-bound Prepared Effect Programs or typed blockers, prepared visual Transition definition snapshots/blockers, and one typed Materialization Contract containing the authored canvas, authored Preview raster scale, and Basic Title safe-area facts covered by the same conservative author fingerprint. Preview may continue across unrelated blocked intervals. Each requested Sequence instance first evaluates its dynamic Effect graphs and admits the complete per-Sequence plan against the concrete consumer. External-resource revalidation is an explicit low-frequency Seam, distinguishes retryable external change from author/definition repair, and never performs filesystem work on a frame lookup.
_Avoid_: Recursive Project closure hidden inside one Program, second Timeline interpretation, materializer reopening a Sequence by ID for canvas/title settings, readiness-only preflight presented as execution admission, per-frame definition/LUT resolution, unavailable Effect rendered as identity, one missing later Clip disabling the whole Viewer, resource polling in the hot cache path

### Prepared Visual Range Closure

The immutable renderer-owned recursive dependency capture for one inclusive root Sequence range. It pins exactly one Prepared Visual Program per selected Sequence under one Effect Definition Registry Revision, validates each Program's Sequence identity/revision and Prepared Visual Author Fingerprint, and accumulates only range-reachable Sequence, file-backed picture Asset, Transition, and Basic Title font identities. Reachability comes from Prepared Visual Schedule interval queries plus exact nesting/retime projection and conservative finite-or-unbounded temporal expansion; active-path cycles, depth overflow, duplicate Sequence identities, missing children, or mixed registry revisions fail closed. Export snapshot capture and Preview lookahead use this same closure. It owns no per-frame Render Plan, pixels, decoder/GPU state, audio semantics, presentation, or publication policy.
_Avoid_: Whole-Project dependency scan, frame-by-frame range scan, Export-private nested walker, unrelated Sequence prewarm, revision-only Program acceptance, range closure confused with per-frame execution closure

### Prepared Visual Frame Closure

The transient renderer-owned recursive execution capture for one exact root frame. It composes already evaluated per-Sequence Render Plans and consumer admission payloads, copies each node's typed Materialization Contract from its exact Program, projects every nested source time once on the child's Evaluation Grid, rejects active-path cycles/depth overflow/missing handles, fixes each child canvas from the child's exact Program contract plus consumer runtime divisor, fixes Program Color Context, and binds ordinary, Transition-left/right, and exact temporal samples to distinct placement-instance paths. Preview and Export consume this same closure; equal child Sequence/frame values reached through different placements remain distinct instances. After every binding is frozen, the consuming Module may atomically replace per-node payloads through `try_map_payload` while inspecting only this immutable closure; Preview uses that Seam to bind parent Nested Effect routes to the exact child execution raster rather than guessing the parent canvas. Their materialization contexts retain only closure nodes plus frozen media/color execution facts, never a raw Sequence collection or complete Timeline snapshot. The closure stores no media pixels, GPU resources, pending state, presentation, encoder, or publication policy. Before CPU materialization it exposes one checked conservative nested-output active-byte estimate admitted against the consumer's existing Timeline compositor grant.
_Avoid_: Preview/Export private nested walker, `(SequenceId, frame)` used as instance identity, temporal demand inferred by a current-frame walk, materialization-time Sequence lookup, caller-selected child rounding/color/canvas, pixels cached in the semantic closure, unaccounted child working frames

### Prepared Visual Execution Module

The renderer-owned iterative materialization driver that validates one Prepared Visual Frame Closure as a rooted instance tree, invokes the Preview or Export Adapter exactly once per reachable node in deterministic child-before-parent order, exposes only already-materialized direct-child outputs plus the exact inbound binding, and returns the root output without owning decode, generated pixels, compositing, pending state, presentation, encoding, or publication.
_Avoid_: Preview/Export recursive materializer, Adapter-selected traversal order, child output addressed outside its owning closure, renderer-owned media provider, generic application worker pool

### Picture Geometry Projection

The deterministic affine conversion from source and output authoring extents to
the concrete sampled extents used by one Preview or Export execution. Authored
Clip transforms never change when decode quality or delivery resolution changes.
One resolved picture contract applies encoded sample aspect ratio, typed scan
identity, and cardinal display orientation before the Clip transform, rejects
unsupported matrices, and keeps Sequence sample aspect ratio at the
Viewer/delivery boundary. Interlaced/unknown sources bypass progressive-only
proxy artifacts. Proxy generation otherwise preserves the original stored
orientation and resets only the proxy's physical SAR, so source and proxy share
the same interpretation.
_Avoid_: Applying authoring-space scale directly to a downsampled source,
delivery-size-dependent author state, decoding one cache entry at multiple
unstated extents

### Program Picture Sampling

The Renderer-owned projection of one encoded Program picture into either one
progressive exact evaluation or two display-ordered full-raster field-time
evaluations with explicit extraction parity. Effects, Transitions, nesting,
temporal demand, seeds, and caches consume those ordinary exact samples; only
the Export Interlaced Delivery Module vertically prefilters and weaves them.
_Avoid_: Woven frame entering Effects, same timestamp for both fields, encoder
field flag treated as pixel semantics, float master interlace

## Relationships

- A Timeline Export Snapshot freezes each reachable picture dependency's full source extent together with its source fingerprint. Delivery-sized decode is a sampled representation, not new author geometry: media, nested Sequence, generated source, and Transition endpoint transforms all pass through the same **Picture Geometry Projection**, and the sampled extent is part of decode-cache identity.

- The **GPU Working Float Policy** is also the physical storage authority consumed by the GPU Visual Frame Module, Viewer spatial, nested Export working transforms, and all scene-working resource estimates. Export retains the exact decision; Viewer and Export reject any mismatch between admitted bytes, policy format, and the actual working handle. DataTexture/AlphaMask, output carriers, LUTs, deliverable pipes, and Render Cache retain their separate typed formats.

- A **Prepared Visual Program** is the production visual-evaluation representation shared by Preview and Export. Its hot cache key is exact Sequence identity, **Sequence Author Revision**, a versioned conservative **Visual Author Fingerprint**, and Effect Definition Registry Revision. Its **Prepared Visual Schedule** owns only interval selection and shared immutable Clip/Transition author snapshots, which must remain semantically identical to the direct Sequence reference Adapter at every half-open edge. Program preparation failure cannot replace a valid revision; Clip/Transition blockers never become identity output. A **Prepared Visual Range Closure** is the only recursive range-dependency interpretation: it pins the exact Program set and registry revision and owns nested range/cycle/depth, media, Transition, and Basic Title font-query reachability. Preview cold-start lookahead and Export capture consume this same closure instead of walking author Tracks/Clips. Export treats the selected root range, exact nested current-frame closure, and every nested frame in the admitted temporal-demand closure as one candidate capture, atomically publishes its job-local Program set only after every reachable Sequence binds the same stable Effect Definition Registry Revision, and never prepares an unrelated Sequence merely because the Project snapshot retains it. It rejects only blockers reachable from that closure and never consults the mutable registry during admitted frame rendering. A prepared Effect with external dependencies cannot be reused across Sequence revisions before explicit re-observation.

- Preview and Export dynamically evaluate every reachable **Prepared Visual Program** frame and complete concrete consumer execution admission before any media decode or generated-source work; Export does so before audio rendering and encoder creation. Graph identity may skip pixel operations only after admission and can never erase temporal, state, exact execution-mode, lifetime, or transfer obligations.

- A visual Transition author type, definition, or Property Bag is not execution evidence. Product support requires the shared Preview/Export render projection and verified backend path.

- Every renderer-stage exchange uses a **Color Frame Contract**. OCIO transforms process RGB only and require straight/opaque coverage; spatial filtering may materialize a typed premultiplied internal frame but must restore the declared public association before the next Module.
