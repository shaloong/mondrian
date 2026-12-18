# Bind native image inputs by their declared Clip

Status: accepted incremental design. Product Transition uses the original
Catalog, Sequence authoring, Preview and Export paths. General uses the native
and Rust resident adapters, registered Definition/PreparedEffectProgram image
sources with explicit Core input bindings, and native GetTimeDomain. Arbitrary
NLE authored source recipes remain open.
Current evidence and remaining work belong in
[the OpenFX capability matrix](../dev/native-openfx-standard-features.md),
not a chronological build log in this decision.

## Problem and decision

A single Source service cannot distinguish two declared inputs at the same
time. Reusing SingleImage, encoding a Clip name into time, or special-casing a
plugin would select the wrong pixels, metadata or image identity. Bind every
connected input by its exact declared name and retain its independent image
contract. Display labels, array order and reusable backing addresses are not
identities.

Keep the existing graph, source mapper, processor bank, Control, image leases,
parameter transactions and resource ledger. Format adapters translate contracts;
they do not own a second executor, decoder, parameter store or output cache.
The existing Timeline owns External VideoTransition, stable endpoint identities,
PropertyBag and the sole Sequence range. General with image inputs needs real
source recipes and its actual owner family; do not fabricate a VideoTransition.
An Output-only descriptor can use a real ordinary EffectNode and NoImage.

## Execution and ownership

`NamedImages(NonZeroU16)` means explicit output staging and compiler-bound slots,
distinct from SingleImage and NoImage. The immutable binding retains occurrence,
slot count, author clock, admitted input alpha and an Arc provenance token.
Equal IDs/count/clock cannot prove compiler origin. The original source service
validates that token, active invocation and concrete working color space before
materialization. `SceneLinearRgb` alone does not identify RGB primaries.

An Effect-owned named producer uses the existing `CustomSource` value, with no
eager entering-image edge. Its explicit output alpha and matching occurrence/slot
proof are checked before processing. Scalar and finite temporal dispatch use the
same named binding activation and original bank. Registered Definition decoration
already retains its actual owner and geometry; no parallel node/executor or fake
Transition identity is needed. Ordered VideoTransition endpoints keep their own
existing execution path.

Session and nested Resources use the same role dispatcher, bank, Control and
resource ledger. A stack-borrowed trace refuses direct or indirect re-entry of an
active named occurrence, including another provider revision. Nested bindings,
source services, RGB converters, feedback bases and sticky stops restore on
return, error or unwind. A source/conversion/destruction panic remains an input
failure; it cannot quarantine the waiting definition. Product compilation retains
the original definition revision, availability and extension fault policy.

The bank's internal `invoke_with_resources` owns the borrowed occurrence, named
call/shared-input scope and Resources restoration for one admitted action. It owns
no raster or native instance and adds no admission, retention or fault authority.
Legacy prepare/completion checks and atomic fixed staging remain at their original
boundaries. This extraction does not introduce a metadata/full-image bank API.

Source callbacks prepare immutable work, then return their mutable source loan
before DSP runs on the waiting bank/Control/CPU lease. Inline temporal programs
and admitted host work share that boundary. A named service may freeze an admitted
deferred preparation when selecting exact image metadata needs that original bank.
After loan restoration, it receives the original Resources and Control, with an
admission context charging the caller, frozen recipe and new backing together.
The returned ordinary prepared input must have prior admission. Ready services
keep their inline path and acquire no additional box. Forwarded short-lived
Controls preserve both paths, original scope, deadline and sticky cancellation.

Preparation after loan restoration may fulfill legitimate demanded upstream
images: OpenFX UserEdited InstanceChanged/EndInstanceChanged can request images.
Do not replace unknown metadata with absence, infer output alpha from the waiting
image, or create another native instance. Image time, geometry, ROI, sampling,
origin, format and published capacity must match the admitted request. Retained
CPU leases keep resources alive, never permission to execute a revoked attempt.

The resident output-domain query uses that same native instance, serial gate,
author snapshot, source service, feedback and stop authority. It runs the ordinary
frame prelude through Clip Preferences, FramesNeeded and RoD, then returns actual
output alpha and canonical/pixel support without allocating the render output or
calling BeginSequenceRender/Render/EndSequenceRender. Lawful UserEdited callbacks
may still demand upstream pixels. Source contexts require actual entering
metadata and the original image source; no viewport-sized dummy may replace it.
Its actual extent/format enter the ordinary frame request. The shared admission
checks extent, representation and sampling after the original owner checkpoint;
invalid input cannot advance the native serial, and cancellation takes precedence.

RoD describes support, not an allocated image's bounds, stride or origin. The
domain carries its requested sampling; both child and parent validate the grid
with the native renderer's existing exact inversion, including empty support,
instead of introducing another rounding tolerance. Wire v29 requires an explicit
Pixels/OutputDomain/FullImage purpose with distinct terminal responses. The query
does not yet expose a Core bank action or publish to nonempty authored NLE inputs.

The native `render_image` entry runs that same prelude, then asks one serialized
host callback for a complete CPU Float RGBA target before Begin/Render. The caller
admits and owns all backing through return; the callback cannot reenter SDK work.
The image spec distinguishes support from allocated bounds and describes tightly
packed rows from top to bottom. Empty support calls neither allocator nor Render.
Capacity, alignment and input/write-span separation are checked before use;
binding the actual target also protects subsequent source views. A metadata-only
named query has no writable span. Only status0/RENDER_IMAGE publishes the spec;
refusal/failure clears it, while caller staging remains unpublished. FrameBorrow
retires every target address.

The Rust adapter uses the original control pump for one owner/serial/spec-bound
output-target request. Before DSP, the parent admits one shared backing, its
returned pixel Vec and bounded path/control metadata together with existing
input backing. It owns the file, mapping and reserved Vec; the child maps that
fixed target only for the native call and drops its mapping before the terminal.
The parent reads only after matching completion, then copies into the reserved
Vec through the original numeric/alpha admission. Later calls or native teardown
cannot change returned pixels. Fault paths retain backing through retirement;
no native address or pixel payload enters JSON.

`query_image_layout` obtains native support, then explicitly applies the current
complete packed CPU target policy through the same `ImageSpec` contract used to
admit actual targets. It performs no new grid inversion, target allocation or
Output Render. The immutable layout preserves support separately from bounds,
actual format/sampling, stride/bytes and original-plane raster origin; empty
support has no raster or synthetic origin. `OpenFxProducedImage::layout` exposes
the actual allocation for comparison. A queried layout is not a resource grant
or permission to render a later snapshot. Parent-only result selection maps to
the original OutputDomain wire action, with layout admission inside the same
QuestionExecutionBudget/publication boundary; no outer absolute deadline may
replace a paused active budget. The C ABI and wire v29 remain unchanged.

Core's top-down origin uses the original session viewport height:
`origin_y = original_height - bounds.y2`, checked before allocation. The returned
allocation height is not that reference plane. Actual support, bounds, sampling
and format remain explicit; empty support has metadata and no fabricated raster.
A budget refusal or parent allocation failure consumes actual preflight feedback
and advances the original serial while preserving a valid instance. Allocation
failure is distinct from budget denial; cancellation retains its original cause.
Child target/control faults retire the worker. These host entry points do not
yet replace the bank's fixed staging contract or implement the NLE source consumer.

Common historical lower stacks are invocation-owned values in that same bank.
Their key includes frozen compiler origin, active host scope, exact image time
and full image contract. A miss freezes the canonical lower-Track recipe; a hit
neither prepares sources nor repeats DSP. Metadata, unique backing and owner
storage reduce subsequent grants on scalar, temporal and named paths. Values
retire before the owning invocation returns or unwinds; failed initialization is
removed. This is not a Session-retained Timeline output cache.

The ordered Float compositor admits the incoming stack plus replacement staging,
executes the registered operation once and replaces the stack once. Current
endpoint work uses only the canonical endpoint over that admitted shared backdrop;
compositing a complete lower-stack-plus-endpoint plan would duplicate the backdrop.
Weak parent scopes permit legitimate nested registered transitions while requiring
a live ancestor with the original origin/time/color context. They retain no
parent pixels. Byte execution refuses Float-only providers before processing.

## Time, availability and frozen sources

Transition input clocks are Sequence author coordinates; the original Clip mapper
then applies retime. Native callbacks never use a render seed or media coordinate
as that clock. Exact image time and the dispatched evaluation/grid are separate:
a seed may be an off-grid or negative hash and is not a FramePosition.
`TimelineTime::to_frame_coordinate` multiplies/reduces exact rational time and
frame rate before Double conversion. Separately rounded seconds/FPS previously
moved representable NTSC samples across boundaries. See ADR 0004 for frame/field
cadence; a parent's explicit cadence chooses a child grid, not numeric coincidence.

FrameRange is nominal producer metadata, not fetch authorization or proof of
absence. Current and historical requests, including outside it, go to the
original producer. Output timing remains the host-owned effect duration. Only an
explicit exact producer absence becomes `Ok(None)`/empty native geometry; missing
recipes, decode errors, cancellation and unknown duration must not become black
pixels or absence. A connected absent port retains its own alpha/PAR/sampling and
historical access. An absent bootstrap without original port facts refuses.

The frozen endpoint's authored output uses, including enabled transitions, define
its nominal Sequence interval. The Clip Effect context includes all enabled
endpoint uses, not only visible trim; source retime and visual membership remain
unchanged. Original immutable snapshots and context equality own invalidation.
Forward/reverse/held sampling and handles share
`MediaInterpretation::resolve_source_sample`, including its exact exclusive-edge
ownership and interpretation grid. Do not add epsilons or infer duration from
frame count, container duration or cached pixels.

Preview/Export retain original Program/closure/Clip/stream/fingerprint/source-
extent/color recipes. Any/proxy and Unit/full recipes remain distinct. Capture
does not map current clocks, decode images, schedule proxies or execute root DSP;
exact source targets bind on demand. Optional source keys may be absent for
ordinary non-callback inputs; callback-required keys and the original historical
recipe remain mandatory. Conflicting recipes and foreign Programs/rasters refuse
before producer publication. Mutable UI/AssetId lookups cannot fill a frozen gap.

Actual submissions retain fresh policy, deadline and cancellation authority while
sharing their frozen source snapshot. In-process output identity includes the
original programs and stream facts, excluding scheduling policy. Arbitrary
invocation-time inputs remain uncacheable; persistent identity encoding refuses
incomplete dependencies. Equivalent image domains may share recipes without
changing the original source-sampling boundary or broker attempt identity.

## Produced images and resource admission

Complete inputs include canonical Clip FX, transforms, opacity, blending and the
correct lower-Track boundary, excluding the consumer Track/higher Tracks/final
Timeline Grade. Historical requests select the original transition and slot,
independently of another transition active at the requested time.

Prepared input work retains frozen pre-Clip-FX producer values and actual
authoring/display geometry, without decoder/client borrows. Effects execute in
the child's source plane; ordered composition uses its Sequence canvas. Media/
nested geometry binds to the same frozen time program and source samples used
for the demand, without projecting child time through the parent grid again.
Unresolved domains, missing batches and raw-pixel substitutions refuse. No implicit
resampling precedes Effects. Complete composites and temporal children share one
materialization kernel; complete work and upstream processor input remain
distinct roles, so only complete work may replace a Clip graph with identity.

Only reachable frozen IR proves a graph needs no entering Source. A NoImage
provider alone cannot prove this: disabled generators, masks and other sampled
times may still need the original source. Source-free work uses explicit owner
canvas/staging that the graph cannot observe; empty ROI starts no source work or
DSP. Dead branches retain valid Definition provenance and unique node ownership;
execution modes belong to reachable nodes. Range-level font/raw-source dependencies
cannot be pruned from one evaluated NoImage sample.

Basic Title retains signed crop origins, actual executed density and
`sampled_source_to_author`; treating a crop as the full canvas scales it twice.
Finite history binds the union of actual producer crops, including off-canvas
ink, with admitted/cancellable transparent padding and original frozen fonts.
Raw-title Source metadata performs real font/glyph layout but retains no working
RGBA. Preview uses the original title worker/cache; Export borrows its existing
Session rasterizer. Both use the original bounded source wait. Background title
completion cannot consume a foreground retry pulse or change UI pending state.

Ordinary generated Float prefixes retain their actual format and execute through
the original scalar kernel. They are not forced through the finite temporal
Coverage guard. Temporal/source-backed work retains its checked Coverage contract;
unsupported domains and Float alpha refuse rather than clip. Cross Dissolve mixes
associated scene-linear energy/alpha where required and retains normalized
straight-coverage behavior. Oracles compare one explicit association, including
signed/HDR/emission values, rather than dropping alpha metadata.

The original bank admits all simultaneously live parent/source/workspace/output
backing. Count container capacities, unique aliased pixels and work allocations;
growth includes old and replacement storage. Normalization may borrow canonical
sources, but real copies/conversions require overlap admission. Complete canvases
may be produced before cropping; this is not an ROI throughput or zero-copy claim.
Logical compositor preflight and retained-capacity accounting remain distinct.
Two legal 72 MiB borrowed views must not hit an unrelated native aggregate
allocation policy; the caller's ledger owns that aggregate decision.

## Native boundary and contexts

The native binding table retains validated scalar metadata and bounded exact names.
Pixel arrays/provider contexts are borrowed for one serialized C ABI call, remain
valid through all legal actions and joined plugin workers, and retire through the
original noncopyable/nonmovable FrameBorrow on every exit. No native frame/provider
address survives that borrow. Images distinguish Clip, owner/generation, time and
view even when read-only inputs alias the same backing. Writable Output must not
overlap any input. Metadata-only RoD and actual reads select the same original
port; current absence is independent of connection.

Validate counts/names, per-image bounds, byte arithmetic, representation, PAR,
geometry time and complete packets before replacing a valid binding. Native
validation does not decode media or run the graph on a plugin thread. Same-time
spatial changes, including exact continuous support changes within the same
pixel enclosure, notify the existing instance; advancing sample time alone does
not constitute a spatial change. Notification debt survives a
parameter refusal until its change bracket succeeds; unchanged metadata on the
next call does not prove the plugin saw it. Parameter query contexts retain their
resident Arc ownership separately from FrameBorrow.

Transition requires exactly SourceFrom/SourceTo/Output and the standard host-owned
Transition Double. Its implicit progress is an anchored, clamped function of the
sole exact authored elapsed/duration ratio, with requested-time values,
derivatives and integrals; no invented animation keys or current-frame constant.
An exact reassertion of the host's [0, 1] display range is a no-op. Reject
changes and resets. The plugin cannot mutate the host's progress value.

General requires Output and binds actual declared input names. Required inputs
must be connected; omitted optional clips stay disconnected. The current native
profile accepts scene-linear Float RGBA connected images with explicit per-port
alpha/PAR and capability admission. It does not silently reinterpret an Alpha-
only connected clip or incompatible negotiated preferences as RGBA. A disconnected
optional Alpha mask does not reject otherwise valid RGBA processing.

A configured General layout may have zero connected inputs; an empty vector
cannot select legacy Source semantics. An explicit configured state and the
actual named ABI entry distinguish zero-input General from legacy rendering.
General's ordinary parameter named Transition has no Transition pseudo-parameter
authority. Filter/Retimer may also use this native Clip table with exactly the
standard Source and the original SingleSource profile; this does not turn their
Core SingleImage role into NamedImages. Admission follows the actual context,
not the presence of a table. Source representation must match its FrameInfo;
the existing non-multiresolution viewport restriction remains. Generator retains
its Output-only profile. Legacy eager native entry points remain available.

Empty Source supplies no dummy raster or output allocation. FrameBorrow owns
action-scoped views and providers through teardown.

Resident27 freezes `Source`, `OutputOnly` or `Named(exact names)` at preparation;
General requires the explicit Named layout, including Named([]). Transition keeps
its fixed From/To order. Bounded variable input packets and per-port ranges use
the original source arena, Core slot proof, processor bank and resource ledger.
The compiler's connected slot order need not match declaration order. Describe7 and
Catalog4 now carry copied native Clip definitions from the same parameter/context
epoch; the old parameter-only C ABI remains available. Declaration order, exact
names, optional/mask/temporal flags and standard components survive native teardown.
These are capabilities, not connections or image availability. The ordinary Clip graph correctly
rejects NamedImages without its compiled host layout; preserve that guard.
Disconnected optional and connected absence stay distinct.
Zero inputs use the existing source-free role, not a zero-valued NonZero proof.
An Output-only General descriptor proves Named([]) without any source choices.
The existing definition builder can admit it for ordinary Clip authoring, keeping
General identity, GetTimeDomain and an explicit Some([]) invocation range vector.
Any declared image input, including an optional one, still requires author
connection intent and real recipes. A caller's configured empty layout alone
does not prove that intent. Preserve the named-layout guard and Float RGBA admission.

Image topology belongs to `Clip.effect_image_inputs`, keyed by the actual EffectId
and exact port name. EffectNode remains the sole parameter owner. A missing row
keeps the existing definition contract; a present empty row means explicitly zero
connections. Sources are the occurrence's entering image (`Upstream`) or another
same-Sequence `ClipImage`: its original content/color/effects/masks/grades before
placement transform, opacity and blending, independent of contribution visibility.
Owner author time maps through Sequence time to the source Clip's author time;
the original source mapper owns retime. Nominal bounds do not prove availability.
Strong references, picture-source admission and cycles are validated even when
disabled. Copy forks Effect identities and remaps only copied source Clips; a
dangling destination reference refuses the original transaction. Schema36 adds
these typed rows; genuine35 migrates with no inferred connections and old readers
refuse36. The original Renderer prepares an explicit empty row through the actual
input-aware Definition and retains its factory across parameter edits. Missing
intent is not an inferred empty selection; a fixed Definition cannot consume a
row it does not declare. The source-aware compiler binds nonempty connections
through the original graph, parameter store and clock.

`AppState::set_clip_effect_image_inputs` uses the original authorable-Clip guards
and Sequence transaction. No-ops create no history or revision; foreign Effects,
locked Tracks, dangling references and cycles refuse without changing authored
content. Connection history and persistence preserve the real Effect identity.

An input-aware Definition selects an immutable factory for an actual Effect,
ordered connected names and owner clock during preparation. It does not resolve
Timeline sources or instantiate native code. Repreparing the same Definition
revision and Effect with the same names/clock reuses the provider revision;
nominal range edits update dependency identity without changing that selection.
Every Prepared Program receives a fresh named-source proof. A proof from a prior
program cannot authorize the new source snapshot, even when its factory is reused.
Producer selection belongs to the invocation's shared complete-image
lookup and source-service request. A common dependency such as a Transition
backdrop has its own selection. A slot selection uses a compiler-bound producer
slot, which several ports can share when they resolve to the same source. The
regression reads two equal-descriptor images with distinct pixels and verifies
that the repeated slot reuses its complete value.
`input_for_named_processor` returns the original entering stack prefix at the
requested author time; legacy `input_for_stage` continues to refuse CustomSource.
Typed finite/unbounded nominal port labels never authorize a fetch. Resident
wire31 encodes signed infinite Clip endpoints as explicit JSON strings, never
null or an invented finite bound. Render/query times remain finite. Names and
representation stay bound to the native owner; valid nominal-range edits update
all metadata atomically and use the original Clip-change notification path.
NaN, reversed ranges and infinite points refuse before actions/output writes.

Production General registration uses the exact original class/version key and
PropertyBag parameter compiler. Any declared input, including an all-optional
declaration, requires explicit selection during program preparation. Missing
required or unknown connected ports refuse through the native layout validator;
omitted optional ports stay disconnected. Output-only descriptions retain the
fixed NoImage path. Finite nominal intervals use the owner grid, including signed
endpoints; Unbounded lowers to the actual infinite native domain. Neither alters
the owner clock, Timeline interval or original producer's image availability.
Check finite, unbounded and finite ranges in sequence on the same owner.
Exercise requests beyond 32-bit sentinels, cancellation and recovery.

General queries GetTimeDomain after applying the complete author snapshot and
Clip changes, before preferences/RoD/Render. ReplyDefault ignores residual writes
and unions non-optional input ranges, or supplies unbounded support if none exist.
A handled result requires two ordered non-NaN endpoints; a finite single frame
and unbounded support are valid. Only subsequent Output mapped/unmapped range
queries use this invocation-local result. Timeline bounds and the upstream image
service keep their authority. Clip getters never dispatch another native action;
creation/change callbacks use the current default before the query completes.
Input ranges remain frozen at preparation: edits require a fresh owner; parameter
edits re-query on the existing instance. This time-domain query adds no C ABI/IPC
or author fields; the separate typed image-connection schema is described above.

Reserve the bounded reply-packet capacity before incrementing the native request
serial or submitting work. A parent allocation refusal at this point must retain
the healthy processor; a later Source failure/cancellation uses the original
retire-and-reap path. Native names borrow immutable Prepare storage during each
call. Account for layout/name copies and per-port metadata in the existing ledger;
this is not a whole-plugin heap or RSS cap.

## Failure, authoring and verification

Typed pre-wire InputFailed/Canceled while native getImage awaits its reply enters
the existing sole stopped state and bounded Cancel/terminal handshake. Preserve
the original error and backing until terminal response or verified child
settlement. Partial writes/protocol faults retire immediately. Cancellation,
deadlines and parent memory refusal stay the original invocation's authority;
valid refusals can preserve the instance. Publication remains atomic even when
private staging was written before an action failed.

Product Transition uses an exclusive Definition evaluator and original flat
author snapshot, PropertyBag and generation/fault policy. Clip instantiation and
Clip graphs reject that family. The browser/Inspector use immutable registry
metadata; activation re-enters authoritative exact-definition, endpoint, range,
Track-lock, duplicate-pair and source-handle admission. No metadata lookup creates
a native instance or evaluates render parameters.

All parameter/reset/key/gesture/resource actions carry the real owner and existing
addresses. `AnimationOwner::Clip/VideoTransition` is transient container identity,
not a project schema or second parameter authority. Transition keys use unclamped
Sequence time; Clip keys keep their bounded author interval. Curve viewport and
legal author bounds are separate. Copy preserves complete raw channel/key metadata;
Cut/Paste use original transactions/guards and fresh key IDs. Rollback restores
author content/Redo while revisions remain monotonic for playback/cache safety;
content equality must ignore revision and assert monotonicity separately.

## Complete images and producer support

The original bank image actions query allocation metadata or return
complete allocated Float pixels through one reachable compiled occurrence. Session
and borrowed Resources retain the original key, storage/Control/input provenance,
feedback, failure and retention path. Capabilities are frozen with the binding;
unsupported actions and invalid caller inputs refuse before native work without
quarantine. Optional residency may evict between calls; metadata is no execution
lease. SingleImage receives a borrowed EffectFloatImageInput:
Viewport retains the existing exact-extent contract; Complete borrows the sole
EffectFloatImage payload/layout, independently of the nominal invocation viewport.
Some(Complete(empty)) is connected, unlike None for NoImage/NamedImages. Unknown
support stays unknown; no duplicate metadata or raster is manufactured. Actual
input Vec capacity is charged beside the original active/output grants. Domain,
representation and samples validate before provider work, using the original
Control. Changed input allocation/support does not change the nominal instance
key. Nested Resources calls retain the waiting invocation's bank and explicit
held-byte accounting. Complete input uses the resident Clip transport below,
without another owner.

`Layout` carries the actual input layout without pixel backing. It is admitted
only for layout queries; image production refuses it before provider/bank work.
`frame() == None` therefore does not prove empty support. A nonempty OpenFX Layout
input requires the original source service even if a particular query never
fetches pixels. It retains no input pixel bytes, not a promise of allocation-free
native session setup or no lawful upstream DSP.

`EffectFloatImage` moves the actual Frame/origin, or retains the empty output's
format/sampling with no fabricated raster. Layout derives from that sole payload.
Before nonempty allocation, the existing ledger admits complete simultaneous extra
backing and explicitly bounds returned capacity. Original native Pending owns its
map/file/reserved Vec until matching terminal; Core checks capacity, representation
and controlled samples before retention/publication. Borrowed callers include
returned pixels in later held-byte accounting, as for other owned graph outputs.
No extra cache, allocator, native instance or clock owns that backing. Legacy
processing retains its fixed viewport/storage checks.

Native preflight failures retain the existing Host distinction: exact ledger denial
versus target allocation/IO refusal after metadata/parameters may advance. Core
preserves that phase and actual feedback; its one bank decides residency. It does
not describe advanced native preflight as no state advance.

A backing allocation may extend beyond fractional support. Exclude its
fringe from pixel reads, preserve signed origins, and distinguish an empty
image from unknown support. Layout-only queries carry metadata without
pixel backing or authority to render. A missing exact support value cannot
be inferred from a storage rectangle.

The source-service bridge carries a mandatory
EffectProcessorInputSupport declaration through original Temporal/Host preparation
and resolved pixels. Raster explicitly guarantees that the selected complete raster
defines support; Producer carries the existing EffectImageSupport. Neither is
inferred from a generic allocation-only layout. The original layout checks
support/allocation/empty consistency before source DSP. Pixel-only consumers keep
their existing API; geometry consumers retain the declaration.

The native adapter uses the same source grid policy for checked reference-plane
translations with the actual PAR and axis scales. Shared-plane axes preserve their
original continuous bits; overflow, grid mismatch or a nonempty interval collapsed
by translation fails explicitly. It does not require every floating addition to be
exact. Empty support keeps its real coordinates without pixel backing. Regional
payload placement uses allocation origin/height, not the support's top edge.
There is no new source clock, executor, cache, project schema or native wire change.

Cold ROI and later full native fetches may have independent mappings with the same
content UID. The original SourceArena deliberately retains both mappings for their
action-scoped leases. Verify each real stride, stable UID and corresponding pixels
after upgrades/concurrent reads; cross-mapping pointer equality is not required.
The shared Core backing identity is checked separately from native IPC copies.
Nominal input FrameRanges derive from the original source owner and may be
unbounded. Wire31 uses explicit signed infinite endpoint strings, never JSON null
or spatial sentinels. Finite/unbounded/finite metadata updates notify the same
native owner atomically without changing Timeline bounds or authorizing pixels;
render/query times remain finite. Invalid ranges refuse before publication.

Runtime Source lookup includes the current time, independently of the initial
additional-history payload's duplicate-current exclusion. Every SourceArena
binding retains its declared current geometry. The parent compares a late
current reply with that fact before publishing a map, preserving an upstream
InputFailed and the original bounded cancellation handshake; the child checks
the same fact. An interrupted owner retires without quarantining the waiting
plugin. The existing bounded dynamic-provider budget still applies; the largest
mixed initial-history/lazy-current case remains unqualified.

Both input forms use one native Source table/owner. Its sampling follows the
validated current invocation, while General/Transition ports retain their PAR
binding. Shared checked projection preserves exact support independently of
padded allocation. The legacy identity copy requires an explicit borrowed current
image with exact viewport geometry/representation; it never materializes a
producer merely to attempt identity. FrameBorrow still retires every pointer.

EffectImageSupport::rebase_raster_reference now owns the shared checked reference
conversion. Raster placement/storage do not move; unchanged continuous axes keep
their bits. Changed axes refuse interval collapse/nonfinite results, and wide
integer intermediates avoid rejecting representable final coordinates. The
OpenFX adapter still applies its native integer range and pixel-enclosure policy;
Core does not choose another grid or reinterpret padding as support.

Failure attribution is independent of instance disposition. InputFailed
means this invocation was interrupted and its state is retired. The distinct
PreflightInputFailed is permitted only before this invocation's stateful/native
actions or pixel mutation. The original bank alone may retain that healthy
instance under its existing limits; stops still win. OpenFX emits this outcome
only at parent input admission, before submitting a native request. Native RoD or
parameter actions already entered do not satisfy that boundary, even without DSP.
This is not rollback or a second ownership/state mechanism.

## Placement, failure and temporal inputs

Local CPU operations consume supported pixels, excluding allocation fringe, on
signed regions positioned in the nominal frame. Existing finite-image boundary
kernels remain in use. Native image actions preserve padded backing until a CPU
consumer actually needs it. Joins align on the owning graph's raster plane and
evaluate a finite rectangular union with transparent exterior; unknown continuous
support stays unknown. Opaque samples do not imply opaque exterior. Normal Over
and mask/matte laws share the original pixel algebra, preserving Float emission
and refusing inadmissible alpha rather than clamping it.

Structure/feedback are preflighted before provider work; actual outputs, fan-out
copies, retained pool capacity, scratch and feedback are admitted before their
allocation or invocation. Last-use ownership moves through the original loop.
A late refusal never replays an already executed prefix. Support/placement
failures are typed errors, including explicit Preview classification.

A per-processor query and layout union alone cannot plan an entire upstream
chain. A layout action uses the original scalar schedule/use-count
loop: its value table holds real Image or Layout values, never fake empty pixels.
`execution_layout.rs` implements node actions, not another traversal or executor.
Session `query_compiled_image_layout_f32` and the Resources counterpart share the
original bank, Control, feedback, stop and working-set ownership. Queries neither
read nor publish the scalar-frame cache; existing viewport execution retains it.

Support union, tightening, sampling, alpha joins and domain-format transitions
share pixel-path rules. Metadata needs no pixel color converter, but retains hard
domain blockers. Variable outputs require a real provider query; fixed-frame
legacy dimensions and alpha are inferred only from their contracts. Negotiated
alpha requires the existing query capability, with the actual fixed-window
preparation key. Unavailable queries return a typed refusal. Metadata-table
admission is a conservative logical policy, not allocator or whole-heap evidence;
a returned layout is neither a pixel lease nor a promise of later Render success.

The private placement value carries owned pixels, signed origin and support;
it owns no processor, clock or cache. Physical placement still refers to the
original source plane, never the new allocation's center. Sampling clamps taps
to support rather than padding. Integer Normal placement preserves finite Float
alpha and emission without resampling. Actual resampling/artistic operations
retain the existing representable-Coverage frontier and typed refusal. Fixed-frame
cache and fast paths remain; image producers bypass fixed-canvas initialization.

Recursive processors must rebind the source service to their actual frozen Clip
scope. The two-native-level control exposed a parent-bound service rejecting a
valid child Program/frame. Its original source owner now attests the descendant
path, frozen definitions, raster and color before lending the existing service
for that child. The original compiler/Program/frame guard then runs in the child
scope. Source-free prefixes also require attestation; legacy pixel-only sources
refuse an unproven scope. Parent current pixels are never substituted. This adds
no executor, bank, cache, author state or time mapping. An ordinary Clip job
can omit an explicit node while retaining its original frame closure. Preview
resolves and validates that closure anchor for contextual inputs, media recipes,
Title materialization and child preparation; it preserves the distinct optional
current-Clip context instead of replacing it with the root node.

An upstream edit can replace a named input's association across that Clip. It is
not a change to the consumer's prepared output storage. The native table validates
all incoming views against their declared association before atomically updating
metadata and notifying the existing instance. Late pixels, opaque alpha and
invalid/partial tables still fail closed; the mandated current Source retains its
separately prepared association. [Clip preferences](https://openfx.readthedocs.io/en/main/Reference/ofxClipPreferences.html)
observe these original source facts. Samples retain their declared alpha
association across resampling. Residency permits eviction between requests.
Authored Clip `Upstream` has these finite native-NLE qualifications. Slots are
resolved by the original compiled binding and frozen schedule row, independently
of author row order. All Upstream ports share that Definition's entering value
through the existing scoped shared-input service. Complete prefixes defer DSP
until the original source loan returns; fixed-window Frame producers retain
their original materialization contract. The bank's invocation reference, the
producer allocation and the project canvas remain distinct. Raw source rasters
retain their signed layout/support through the same borrowed scalar executor.
The producer's actual format/support remain authoritative when shared work is
requested again using that returned format. An initial incoming Float reference
must not switch a Coverage result between complete-image and fixed-frame
representations. The strict shared-recipe equality check remains intact. Static
named values use one representation and one pixel-source resolution per
nonempty same-time invocation; legacy Frame-only generators keep their explicit
fixed-window contract. No plugin-name policy or alpha normalization is added.

Source dependency preparation follows existing IR inputs and original stage
entering-value links: a named NoImage node can still depend on raw Media, while a
true source-free Generator cuts that dependency. Core direct IR reachability is
unchanged. Check shared and empty prefixes, different media and canvas sizes,
provenance refusal, transitive source cuts and the number of resolutions.
`ClipImage` resolves the compiled port through the frozen schedule, maps the
requested Clip time through Sequence time, and evaluates the source's own image
graph before placement on its producer's raster. The original bank shares
completed inputs by source Clip, time and image representation. Preview hands
off the frozen recipe from inline preparation to its later CPU jobs.

When a named picture's render scale differs from the consuming invocation,
metadata projects its continuous support onto the invocation's raster reference
and retains the source pixel aspect ratio. Pixel requests resample the completed
picture once on a shared-input miss. They use the same support projection, and
regional reads use that result. The existing budget admits both Float32
allocations and the original control carries cancellation. Matching scales
pass through the original image. This follows the distinction between image
PAR and effect render scale in the [OpenFX coordinate system](https://openfx.readthedocs.io/en/main/Reference/ofxCoordSystem.html).

For a current-time Adjustment Upstream input, the existing Float32 compositor
pass lends its lower canvas only to the exact Clip input scope. The prefix uses
the original processor bank, and the pass blends the result after the borrow
ends. The OpenFX adapter retains the exact author time when a request repeats
the action's native double. Other request times use the native clock conversion.

An off-time Adjustment request maps Clip author time to Sequence time and
evaluates the existing ordered compositor prefix up to that occurrence. Preview
and Export freeze the prefix's potential source recipes, including preceding
same-Track clips and Transition endpoints. Pixel execution reuses the original
processor bank and stays inside the admitting pass, including its initial
background and cancellation. The current input retains the borrowed raster.

Preview publishes accepted preparation receipts even when composition has
already selected its own work scope. Receipt ownership stays with the completed
invocation, and generation/epoch retirement discards late observations.
Transport retirement also releases transient evaluations that own no decoder
lease. Exact reusable resource-free evaluations retain their existing reuse.

Named Media pictures with finite temporal graphs bind the original Clip time
program to the source producer's raster before placement. Preview uses the
original decoded source wave and Export uses the original media layout and
decode plan. Layout queries cook no coverage tiles. Pixel work keeps the
original Clip scope and runs on the waiting invocation's processor bank. The
completed raster passes through the existing picture grid and region adapter.
The negotiated format check for an ordinary Source still precedes allocation.

A named Solid picture binds that same temporal batch to the original
procedural canvas. Frame-origin admission proves the scope, and the frozen
program supplies Solid samples at the requested times. Layout requests retain
no coverage tiles. The waiting processor bank executes admitted pixel work and
publishes through the existing picture grid.

A named BasicTitle picture binds the frozen time program to the union of its
sampled glyph crops. Geometry queries validate the original samples and font
identity without acquiring RGBA pixels. Deferred work retains the exact crop
domain in the original Clip scope and executes on the waiting bank. Signed
origins align the sampled crops before the completed picture is published in
its local coordinates.

A named nested picture binds its frozen time program to the original child
canvas and color policy. RoD checks the same child sample times without
preparing pixels. The original child closure freezes each demanded picture.
The waiting bank uses the ordinary nested temporal work to validate,
materialize and blend those samples before placement.

Reserve capacity before initializing output pixels. Aligned masks and mattes
can use contiguous kernels. Unequal signed domains require transparent reads
outside support. Test both against the same mask and matte equations.

Verify the input plan with named-source queries, atomic cancellation, regional
and full render checks, project reopen and independent Preview/Export pixels.
See the [current native results](../dev/native-plugin-compatibility.md).
