# Color and Grading

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-core color / mondrian-effects / mondrian-renderer. Related architecture: [color-management](../architecture/color-management.md), [display-management](../architecture/display-management.md).

## Vocabulary

### Project Color Environment

The one persisted, exact Mondrian Standard package, ACES preset, or Custom OCIO engine identity shared by the future-Sequence template and every Sequence in one Project. A Sequence has no engine, override, or inheritance state.
_Avoid_: Sequence color engine, active-Sequence engine, implicit process-global OCIO default

### Sequence Color Settings

The Sequence-owned working domain, media-input policy, and Program Output policy, represented as `working_color_space`, `input`, and `program_output`. Encoded bit depth/range and authored HDR payloads are separate Sequence Delivery Defaults.
_Avoid_: One color-management bag mixing engine, input, Program Output, monitor, and codec representation

### Scene-linear Gamut Repair

Definition-backed point grades that execute before Program Output in the exact Sequence working domain. Gamut Compression is the fixed ACES 1.3 Reference Gamut Compression evaluated in AP1 with explicit working/AP1 matrices and an authored amount. Highlight Recovery preserves working-space CIE Y while reducing above-threshold clipped-channel chroma; it does not reconstruct missing RAW or spatial detail. Both retain alpha and extended Float32 values and share one compiled Preview/Export/GPU semantic path.
_Avoid_: Output-gamut clamp presented as ACES compression, monitor-dependent grade math, RGB8-only recovery, hidden working-space inference, claiming point RGB math restores lost RAW detail

### HDR Zone Grade

The Definition-backed `builtin.hdr_grading` point grade evaluated in scene-linear stops relative to 18% grey. Global controls plus Blacks, Dark, Shadows, Light, Highlights, and Specular each author exposure, saturation, and chroma balance; zone center and width remain explicit. Effects compiles one immutable 512-sample, two-row Float32 table per evaluated author state and working space. CPU and GPU sample that same table, preserve straight Alpha and extended values, and never interpret the grade in monitor/output code space.
_Avoid_: Display-nit sliders inside working-space math, six per-pixel zone branches, backend-specific zone formulas, clipping negative or HDR values, serializing the derived sample table

### Grade Graph Author State

The Core-owned, persistable, bounded creative-grading DAG containing one Input,
one selected Output, ordinary Effect nodes, and explicit Parallel or Layer
composition. Each graph belongs to one named Grade Version inside a
Sequence-owned Grade Definition. Creating a Version copies values once while
forking node, Effect, and automation identities; activating a Version changes
only the active strong reference. Effects is the sole Module that lowers this
author state into a `CompiledEffectGraph`.
_Avoid_: Persisted execution schedule, renderer-owned grading graph, copied graph on version switch, cross-version node identity aliasing

### Grade Hierarchy

The exact Sequence picture order `Group Pre -> Clip Effects/Masks -> Clip Grade
-> Group Post -> Track Composite -> Timeline Grade`. Clip, Group Pre/Post, and
Timeline scopes retain typed references to Sequence-owned Grade Definitions;
referencing one Definition from several scopes is Shared Grade. Timeline Grade
is one explicit full-composite element evaluated after all Track compositing,
never a synthetic Clip.
_Avoid_: UI-defined ordering, Timeline Grade per Clip, copied Shared Grade state, output/display transform treated as creative grade

### Project Gallery Still

A portable Project-owned frozen comparison reference containing one bounded sRGB PNG, source Sequence/time, active Grade Version bindings, the capture presentation fingerprint, and bounded working-linear distribution statistics. The raster is authored reference media inside canonical `project.json`, not a machine-local Preview cache; archive admission decodes it and proves the declared extent. Deleting the still does not invalidate Shot Match evidence already embedded in a Grade Version.
_Avoid_: Viewer-current pixels as persistent authority, unvalidated PNG blobs, cache paths in `.mdp`, live Grade references presented as a frozen version

### Shot Match

The deterministic renderer analysis and App authoring workflow that samples a bounded straight-alpha working-linear frame, derives per-channel 5/50/95 percentiles, solves a clamped Gain/Offset recipe, and commits a fresh Grade Version with complete evidence and fresh graph identities. It is an auditable statistical match, not an AI, semantic, or perceptual-equivalence claim.
_Avoid_: Matching encoded Viewer pixels, mutating the active Version in place, shared cross-Version node identities, nondeterministic full-frame analysis

### Gallery Comparison Session

The transient App/Viewer state selecting one frozen Gallery still plus None, Wipe, or Split layout. The reference PNG is decoded once for painting over either a CPU raster or current external GPU texture; capture requests an exact CPU Viewer result when no evidence-bearing CPU output exists. Comparison never mutates Timeline pixels, Scopes inputs, Program Output, or Project state beyond explicit Gallery author actions.
_Avoid_: Persisted divider position, UI-thread full-frame compositing, GPU surface availability treated as working-linear capture evidence, comparison altering render/cache identity

### Custom OCIO Dynamic Properties

The canonical, persisted Project-engine overrides for OCIO Exposure, Contrast, Gamma, Grading Primary, Grading Tone, Grading RGB Curve, and all eight Grading Hue Curve families. Values are strictly typed and validated against the selected executable route. Static config/processor/shader/LUT identity excludes only the changing payload; CPU applies it on the processor owner thread and GPU updates the resident uniform buffer without rebuilding static backend objects. Result/cache identities still include the complete evaluated values.
_Avoid_: Free-form vendor properties, duplicate property kinds, dynamic values folded into config reload identity, stale resident uniforms, route-missing properties silently ignored

### OCIO Engine Artifact Registry

The bounded process-lifetime Module behind all Preview, Export, Thumbnail, and historical-snapshot color owners. It keys immutable parent Processor graphs by the exact static Project engine and route, builds each cold key once under OCIO's process-global config lease, and keys device-independent GPU shader/LUT/binding/uniform plans by the complete request including dynamic values. Per-key single-flight cells never retain failures. CPU execution handles, Dynamic Properties, concrete wgpu objects, mutable uniform buffers, frame tables, and failure state remain owner/device-local. Every loaded Config enables graph caching while explicitly disabling OCIO dynamic-property sharing.
_Avoid_: Per-frame current-config selection, cache revision bolted onto complete engine identity, shared CPU DynamicProperty state, process-global wgpu objects, failed single-flight poison, unbounded cross-Project artifact retention

### Viewer Display Policy

The validated machine-local user preference applied only after the engine-owned Program Output: one monitor-output intent, optional final ICC device calibration plus rendering intent, and an SDR/PQ/HLG presentation policy. An exact OCIO display/view is admitted only when the active Project Color Environment maps it to a standardized monitor target. The policy is stored in user preferences, never in `.mdp`; actual monitor and surface capability remain Window/platform evidence.
_Avoid_: Second creative output View authority, monitor policy in Sequence settings, ICC profile as source interpretation, user-requested HDR treated as swapchain proof, arbitrary relative ICC id/path

### Professional Scopes Controls

The versioned machine-local Viewer preference selecting Luma or RGB Parade, encoded IRE or transfer-decoded absolute-nits aggregation, exact Program Output or pre-ICC Monitor Output tap, skin-tone line, 75% color targets, and overview/grid/single-scope layout. Waveform mode, scale, and tap form the GPU analysis identity; guides and layout are presentation-only. A hidden Scopes panel performs no aggregation, and none of these controls enter `.mdp` author state or render-cache identity.
_Avoid_: Nits as relabelled code values, implicit tap changes on monitor movement, scopes after ICC calibration, layout invalidating analysis, hidden-panel GPU work

### Signal Compliance

The Core-owned normalized encoded-RGB contract shared by non-destructive Viewer false color, zebra, and gamut alarms and by explicit destructive Export legalization. Viewer warnings classify the selected Program Output or pre-ICC Monitor Output tap, color the monitor-adapted presentation in one fused CPU/GPU operation, preserve Alpha, and remain machine-local. Export `ClampRgb` is frozen in the immutable delivery preset, clamps only the final encoded-float root deliverable before its one integer/YUV quantization, and disables Smart Render. Delivery `VideoRange::Legal` controls code-value mapping and is not a pixel legalizer.
_Avoid_: Monitoring in Project/cache identity, warning colors in Program Output or exports, clipping working-linear pixels, legal range treated as clipping, legalization after quantization, nested legalization

### Program Color Context

The closed, immutable resolved Project engine plus one Sequence's working and Program Output semantics. Its fields are private and its output is exactly one of an encoded endpoint or a parent-working-space handoff. Root, nested, explicit Export, and rendering-View derivation are the only construction Seams; each validates engine/working/output/intent identity and derives tone-map state from whether the selected transform actually resolves a rendering View. A nested context always ends in its parent's working space, is colorimetric, and cannot be promoted into an encoded delivery context. It excludes per-media input tone mapping and machine-local monitor adaptation; the Sequence missing-metadata policy is carried only to derive explicit Media Input Color Contexts during nested Timeline traversal.
_Avoid_: Public field bag, caller-mutated output identity, nested context used as delivery authority, Viewer display target as source interpretation, export codec settings as Program Output, one tone-map boolean reused for input and output

### Media Input Color Context

The exact Project engine, effective working domain, Sequence missing-metadata policy, and per-contribution input-tone-map decision used to transform one media contribution into working pixels. It has no Program Output or monitor target.
_Avoid_: Display ICC profile in source cache identity, Program Output tone map reused as input tone map, parent Sequence replacing nested-child media interpretation

### Export Color Target

The admitted post-composite output intent for one deliverable: follow Sequence Program Output, direct colorimetric conversion to an explicit encoded space, or the Project engine's rendering View for an explicit display target. It is independent from codec, bit depth, range, and chroma.
_Avoid_: Making a Sequence Program Output illegal to request Camera Log, inferring a View from codec name, relabeling unchanged pixels

### Color Execution Modules

The Renderer-owned four-Module Interface separating source interpretation, working-identity conversion, Program Output, and monitor presentation. Product callers supply `MediaInputColorContext` or `ProgramColorContext`; they cannot construct generic stage graphs, mutate Program Output fields, or own shader/backend/resource-table caches. CPU execution reuses one owner-scoped color Session. GPU execution reuses one `GpuColorExecutionSession` and exact texture pool across all four semantic Modules; it is not four runtimes. Program Output and monitor remain distinct stages even when one command stream or owned Float32 raster eliminates an intermediate copy and performs only one final quantization. Low-level stage IR, planners, backend objects, frame identities, and materialization records are private Implementation; an explicitly hidden hardware-qualification Adapter is the only non-product exception.
_Avoid_: Generic color-stage IR as App/Export API, caller-filled Program Output field bag, one runtime/cache per semantic stage, Preview/Export reconstructing Timeline color contexts, monitor adaptation replacing Program Output, repeated float-to-integer quantization

### Camera RAW Development Contract

The Media-owned, versioned source-development identity for one probe-admitted DNG or single-frame CinemaDNG picture. It binds the proven Adapter, fixed-point exposure and white-balance intent, debayer quality, and exact algorithm revision into Preview, Thumbnail, and Export decode/cache identities. FFmpeg owns TIFF/DNG packet decompression and normalization; Mondrian owns typed CFA evidence, deterministic CPU demosaic, camera white balance/matrix development, and the declared scene-linear Rec.709 Float32 output consumed by the ordinary Renderer Source Frame Preparation seam. RAW always has full-range float semantics, bypasses generic RGB swscale, and cannot use proxy, compact-YUV, or native-surface routes in the current slice.
_Avoid_: Extension-only RAW admission, renderer-owned debayer, Preview/Export math forks, persisted float controls, generic FFmpeg RGB presented as controllable RAW development, asset range override applied to developed float samples, CinemaDNG folder sequence claims without sequence authoring semantics

## Relationships

- One **Project Color Environment** privately owns one exact engine value. A Custom OCIO environment must bind every Program Output target used by the future-Sequence template and current Sequences before it can enter an author snapshot; it may retain additional explicit delivery bindings, but one missing or ambiguous required binding rejects the complete candidate rather than producing partial color semantics.

- **Timeline Interchange** is an app-independent bounded translation Module, not a second Timeline. Native OTIO/CMX/FCP XML Adapters and the isolated qualified AAF helper lower into one private exact representation; only the common materializer may construct a detached canonical Sequence after every foreign media key has a product-owned strong Asset binding.

- The OTIO Mondrian color extension may preserve explicit input color identity and only an exact static `ASC CDL -> LUT3D` Clip Grade. A LUT requires URI, processing-space identity, finite intensity, and SHA-256 content binding; other graphs or formats produce explicit loss/blocker evidence rather than alternate grade semantics.
