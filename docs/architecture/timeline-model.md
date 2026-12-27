# Timeline Model

Audio routing uses channel signal stages rather than collapsing whole strips
into one node. Pre-fader taps are produced after the pre rack, while final taps
follow the post rack. Retained main routes target input stages; sidechains target
their exact pre/post rack stage, and Scope processors target every materialized
Track input stage. Internal pre-to-post edges preserve causality. The same
complete retained graph powers atomic author validation and candidate menus,
including disabled connections. Safe same-strip and reciprocal pre-to-post
connections are admitted without weakening actual feedback or source-lock rules.

Mask parameter admission accepts Core's complete or sparse `ParameterValueWrite`,
verifies Mask ownership and lock, and delegates canonical preparation to the
current Mask Property Bag at explicit owner-local time. Applying the prepared
mutation checks the lock again. Mask shape geometry remains a separate typed
authoring operation; parameter channels do not reinterpret shape points.

Audio Rack `RebindNative` is one format-neutral author mutation for CLAP and
VST3. The App probes the selected binary and compares parameter schemas first;
Timeline then requires the same stable plugin identity, vendor where the format
defines one, schema version, and a nonzero new binary fingerprint. It replaces
only the definition binding, preserving automation, opaque state, and Undo/Redo.
The generic Rack action is blocked at the App product boundary so a caller
cannot bypass the format-specific probe.

Clip blend-mode options pair each persisted `BlendMode` with its stable key in
Core's canonical display order. The optional Clip override is a typed Clip
field, not an intrinsic parameter-bag entry. A blend-mode action validates the
selected video Clip and its Track lock, rejects no-ops, then changes the field
through one Authoring Session transaction with Undo/Redo. `None` inherits the
Track mode. UI-only ordering and separator rows never alter persisted values,
authoring identity, or composite semantics.

Core numeric automation persists exact key times, incoming/outgoing handles,
and temporal constraint flags. `AutoBezier` recomputes tangent handles from
neighbors; `ContinuousBezier` keeps the two handles collinear while allowing
different time lengths. Dragging one continuous handle updates the opposite
side to the dragged slope and preserves that side's prior time length. These
constraints run during author mutation, so Preview and Export evaluate the
same persisted curve. Inspector interpolation commands resolve the current
key by stable ID before committing one property mutation.
Manual Bezier presets initialize the incoming handle toward earlier time and
the outgoing handle toward later time.

Audio `EditHandle` carries a stable key ID, temporal side and sparse exact
coordinate edit through the same addressed author transaction as other curve
edits. Timeline admits the Bezier family against the definition schema and
checks owner locks before delegating constraint geometry to Core. Repeated
identical edits are no-ops; invalid coordinates and stale IDs cannot publish a
Sequence candidate. UI adapters do not reconstruct a second tangent model.

Color-context construction delegates target-qualified output View lookup to the
owning Project's exact `ColorEngine`. Sequence preview and export planning never read an
unqualified process-global OCIO default, so a failed ACES or Custom config
cannot inherit a View from the previously active engine or reuse one output
binding under another delivery label.

`mondrian-timeline` owns editorial time and the validated Sequence author model.
`mondrian-editor-state::AuthoringSession` owns project transactions and bounded
Undo/Redo; the Timeline crate has no second mutable document or command history.

Foreign editorial formats never deserialize directly into this author model.
`mondrian-interchange` first inspects a bounded native artifact through a
profile Adapter, lowers it into one private exact representation, requires
product-owned strong Asset bindings, and only then materializes a detached
candidate. The App appends that candidate through one Project author
transaction. Export projects an immutable canonical Sequence in the opposite
direction and attaches explicit preservation/loss evidence. See
[Timeline Interchange](timeline-interchange.md).

Persisted positions, ranges, automation keys, and temporal handles use canonical
exact rational `TimelineTime`. `FramePosition` is an evaluation/display adapter,
not an author coordinate, and the former `TimeTicks = frame * 1000` path has
been deleted. Sequence frame rate remains a
video evaluation/snap grid and display-timecode input, not the universal storage
time base; audio edits may therefore retain sample-accurate boundaries without
creating a second Timeline model.

`MediaInterpretation::editorial_source` retains optional reel identity, exact
source SMPTE reference, and foreign item identity for conform and round trip.
These are source-interpretation facts, not Asset identity, placement authority,
or a replacement for canonical `TimelineTime`. The Core display-timecode
contract owns the exact inverse label parser used at interchange seams,
including drop-frame legality and negative-label handling.

The semantic Move/Trim/Seek inputs receive a complete `FramePosition` from an
input Adapter, and its `time_base` is never discarded.
The App Action Adapter first converts the complete value to exact
Sequence-local `TimelineTime`, then lowers it exactly once onto the active
Sequence video evaluation grid with
`FrameRounding::Nearest`; invalid or negative coordinates fail before transport
or author mutation. A source-edge trim similarly maps the exact source-local
coordinate through the Clip source-time scale to an exact Sequence-local target
and only then applies the same Sequence-grid quantization. The source frame rate
must never quantize a Sequence position. This single lowering Seam makes mixed
24 and 30000/1001 inputs deterministic while keeping the persisted author model
independent of either grid.

## Sequence

A `Sequence` contains:

- stable `id`, monotonic author `revision`, `name`, `role`
- `settings`
- ordered video and audio tracks
- Sequence-owned explicit video Transitions
- Sequence-owned Grade Definitions, Grade Groups, and one optional Timeline Grade reference
- playhead
- optional exact in/out range
- a Sequence-owned `AudioProgram`

Default sequences create `V1..V3` and `A1..A3`. `SequenceSettings` validates
resolution, frame rate, audio sample rate/layout, preview settings, and
color-management constraints. Audio layout is the sole persisted channel
authority; no parallel channel-count field can diverge from it.

### Grade Hierarchy

Creative grading uses one Sequence-owned catalog of `GradeDefinition` values.
Clips retain optional `GradeDefinitionId` and `GradeGroupId` references; each
`GradeGroup` retains optional pre-Clip and post-Clip Definition references; the
Sequence retains one optional full-composite Timeline Grade reference. Reusing
one Definition identity from several scopes is Shared Grade and never copies
author state.

Every Definition owns one to 128 named `GradeVersion` values and one active
Version identity. A Version owns a Core `GradeGraph` bounded to 256 nodes and
32 inputs per Parallel node. Graph validation requires exactly one Input, one
selected Output, closed references, acyclicity, complete output reachability,
finite blend opacity, and unique node/Effect identities inside the graph.
Sequence validation additionally prevents node or Effect identity aliasing
across Versions. Creating a Version copies the current graph once and forks
node, Effect, and automation identities while preserving topology; switching
active Version is an identity change and performs no graph copy. Sequence
duplication independently rekeys the complete catalog and hierarchy while
preserving its internal sharing.

The semantic order is fixed and author-independent:

```text
Group Pre -> Clip Effects/Masks -> Clip Grade -> Group Post
          -> Track Composite -> Timeline Grade
```

Clip-scope assignment and group attachment are placement edits: the Clip must
exist on an unlocked video Track. Group/Timeline assignment and Definition
content edits are Sequence-level operations and do not inherit one referencing
Clip's Track lock. Every App mutation still commits through one Authoring
Transaction, advances Sequence revision/generation once, and participates in
bounded Undo/Redo.

Sequence Program Output admits progressive scan plus the closed interlaced
qualification rows 1920x1080 at 25 or 30000/1001 encoded pictures per second,
TFF only. BFF, UHD interlace, and unqualified cadences fail before author commit.
Clip-local media interpretation may explicitly bind progressive, TFF, or BFF;
the Media Field Processing Module owns physical execution and rejects unknown,
mixed, or contradictory decoded evidence. Explicit unknown PAR remains invalid.
Source SAR, scan processing, and orientation are evaluated before the authored
Clip transform; Sequence PAR never mutates a Clip's X/Y, anchor, scale, or Auto
Fit values.

### Structurally Shared Author Collections

Large ordered author collections use `mondrian_core::AuthoringList<T>`, an
owned copy-on-write list backed by an immutable shared allocation. This applies
at each high-cardinality author seam: the Project's Sequence collection;
Sequence video/audio Tracks, video Transitions, and audio Roles; Track Clips;
Clip Effects, Masks, and audio Component Edits; and Audio Program Scopes,
Transitions, Buses, Outputs, and Routes. Ordered audio processor Racks use the
same list contract. Keyed audio Track channels and processor-parameter
snapshots use the serde-transparent `AuthoringMap<K, V>` counterpart, while
Project proxy-mode membership uses the representation-transparent
`AuthoringSet<T>` counterpart and opaque plugin-state bytes use
`AuthoringList<u8>`. A Sequence candidate
therefore does not deep-copy every Track processor and unavailable plugin blob
before the edit reaches the relevant audio branch.

Cloning a detached Sequence candidate therefore shares these list allocations.
The first mutable access to one list detaches only that list through
copy-on-write; nested lists remain shared until their own mutation seam is
crossed. Callers still edit through ordinary `&mut Sequence`, Track, and Clip
Interfaces, and no interior mutability or shared mutable author state is
introduced.

Candidate transformations must determine no-op cleanup and affected ownership
before requesting mutable COW access. A multi-Track edit may detach only the
Track Clip lists whose authored contents change; validation or compaction that
finds nothing to remove preserves every allocation identity. This is a
long-project locality invariant, not an optional History optimization.

`AuthoringList` and `AuthoringSet` serialize and deserialize exactly as JSON
arrays; `AuthoringMap` remains exactly a JSON object. The Set preserves
`BTreeSet`'s canonical order while making Project clones and typed History
snapshots share one immutable membership allocation. A real insert/remove
detaches it once; a no-op membership request returns before creating a detached
candidate. Allocation sharing, reference counts, allocation identities, and
copy-on-write state never enter `.mdp` author data, canonical fingerprints, or
execution snapshots. Timeline tests require byte-equivalent serialization,
structured round-trip equality, and clone isolation through the full Sequence
→ Track → Clip, audio-processing, and Project proxy-membership hierarchies.

Every shared allocation has a process-local identity used only by the
versioned `AuthoringFootprint` evidence contract. History can traverse several
typed immutable roots, charge a shared allocation once, and conservatively
include retained String/Vec/map/JSON/plugin-state capacity. Footprint
implementations fully destructure author structs and exhaustively match closed
enums so a newly added author field cannot silently escape the retained-memory
budget. This logical payload evidence is not allocator overhead or process RSS;
native memory remains a separate gate.

The same boundary continues inside automation payloads rather than stopping at
the Clip shell. `PropertyBag` shares its private ordered property map;
`AnimatedProperty` and its Channels share their private ordered collections;
exact audio-parameter keyframes and Mask shape keyframes use
`AuthoringList`. A candidate edit therefore detaches only the property, curve,
or shape collection it actually mutates. These containers preserve the
existing JSON object/array shapes and stable author identities; they are an
allocation strategy, not another automation model or mutable-state authority.

### Position Display

`SequenceSettings.timeline_display` is the sole persisted position-display
choice. It contains a `TimelineDisplayFormat` and a signed actual-frame offset
for the Sequence timecode origin. Resolving it with the Sequence video
evaluation rate produces one validated `TimelineDisplayContract`; Viewer and
Timeline ruler consume that same Interface and may not reconstruct counting or
origin arithmetic.

`Frames` displays signed Sequence-relative evaluation-frame offsets and ignores
the retained timecode origin. `Timecode` projects exact `TimelineTime` onto the
Sequence grid using an explicit rounding policy, then applies the origin and
formats SMPTE NDF or DF labels. Drop-frame is accepted only for exact
30000/1001 and 60000/1001 rates. Negative positions remain signed; conventional
SMPTE labels wrap after 24 hours while author time and frame display remain
exact and unbounded within their integer contract.

Display settings never change Clip placement, automation, nesting transforms,
or audio sample positions. Unsupported formats such as Feet+Frames are absent
from the persisted enum and product menu until their film gauge, footage
counting, origin, parsing, and reference fixtures are implemented as one real
contract.

## Author Identity, Revision, and Undo

`SequenceId` is stable identity; `SequenceRevision` is the persisted, nonzero,
monotonic author-transaction generation for that identity. A new or duplicated
Sequence starts at revision 1. Every committed author edit, Undo, and Redo
advances it without saturation. A Project color-environment replacement
advances the Project `AuthorGeneration`, not the persisted revision of every
unchanged Sequence. Resolved contexts and execution/cache keys carry the exact
Project engine identity, so engine replacement invalidates pixels without
pretending that Sequence author bytes changed.
`ProjectDocument.document_revision` is only the generation of successful file
saves and is never a Playback or render-cache revision.

Track, Clip, Effect, Mask, animation-track, keyframe, audio edit/scope/processor,
Route, Bus, Output, Transition, and Role identities remain stable entity IDs.
They deliberately do not each own a second revision counter. The owning
Sequence revision is the conservative invalidation contract; definition,
processor, resource, color, media-source, and prepared-plan fingerprints provide
the narrower cache keys where retaining unaffected work matters. This avoids a
family of counters whose atomic agreement would be harder to prove than the
author transaction itself.

Project validation rejects duplicate Sequence, Track, Clip, Effect, Mask, and
Video Transition identities, invalid strong Transition endpoints, singleton
Clip link groups, duplicate effect-local
Parameter identities, duplicate animation-track identities in one property
owner, and duplicate keyframe identities in one exact automation curve. Audio
Program validation owns the corresponding typed audio-entity uniqueness rules.
Persisted Track height must be finite and greater than zero, so structured
author equality and editor layout never admit NaN or a non-renderable lane.
`AudioProcessorInstanceId` is unique across all Scope, Track, Bus, and Output
Racks in one Sequence; a shared Scope is referenced once in author data and may
materialize several independent generated execution occurrences.
Copy and razor operations must fork the identities specified by the Sequence
audio ADR; Sequence duplication forks every Sequence-owned identity and resets
only the new Sequence revision.

`Sequence::validate_author_contract(ProjectColorEnvironment)` centralizes the
complete local body contract. Project open/edit wraps it with collection-wide
strong-reference and cycle checks; selected-range execution admission applies
it only to the captured root/nested closure before an immutable execution
attachment becomes worker authority. A renderer or exporter must not grow a
second Track/Clip schema validator.

`AuthoringSession` is the only production owner of a mutable
`ProjectDocument`. An ordinary edit clones only the target Sequence into a
detached candidate; it does not clone or install a replacement Project.
Structural operations that can add/remove Sequences, change Project-owned
settings, or require a valid navigation fallback operate on a detached
complete-Project candidate. That complete candidate remains the Project
transaction Interface; it is not retained wholesale merely because the
operation needs Undo. Active-Sequence navigation and its stack are
editor state: Project Undo/Redo preserves the currently viewed Sequence while
it still exists, and selects the restore point's valid fallback only when
the current Sequence was removed. The next `AuthorGeneration` and every affected
`SequenceRevision` are computed before any live authority changes.

One Sequence snapshot commit verifies identity, revision, and complete
canonical `before` content, then assigns a newer Session-owned revision.
`SequenceAuthorContractCertificate` is opaque and non-serialized. It strongly
retains `AuthoringSnapshot<Sequence>` plus the exact Project color environment;
replacement preparation rejects a stale baseline, same/older revision, changed
identity, or changed color context before reuse. The sole full
`Sequence::validate_author_contract` Implementation creates initial evidence.
Incremental preparation always reruns revision/settings/color, Track-domain,
complete identity/link, visual Transition, and Audio Program validation. It may
skip only unchanged local Track, Clip, Basic Title, Transform, Effect, and Mask
validators. Detached-but-equal deserialized storage is compared structurally,
so allocation identity is a locality hint rather than correctness authority.

Cross-Sequence validation uses one opaque, non-serialized
`SequenceDependencyCertificate`. It contains private derived nesting/output
facts and strongly retains the exact canonical `AuthoringList<Sequence>` COW
root plus default Sequence identity that produced them. This strong baseline
makes allocation-keyed per-Track fact reuse safe: while a certificate exists,
mutating a referenced Clip list must detach; any direct mutation elsewhere also
fails exact baseline comparison. Active navigation is not anchored, but every
reuse verifies that its target still exists. Each Sequence fact stores
deduplicated nesting edges, exact nested-output obligations
(parent/Clip/edit/child/output/optional explicit matrix source layout), public
output IDs/layouts, and derived per-Track facts keyed by domain and Clip-list
allocation. Public outputs and channel layout are recomputed for every
replacement. Preparing one replacement detaches only private fact/reverse-edge
map spines and affected parent sets.

Full collection validation and incremental replacement use the same facts
extractor and dependency-contract checker. A replacement extracts only changed
Track Clip-list bodies plus its current Sequence-level output contract. It
checks the candidate's outgoing references and output
bindings, checks existing direct parents whose nested-output contracts consume
the candidate, and rejects a new cycle by walking the existing reverse
ancestors of the replaced identity. It never visits an unrelated Clip body.
Exact author-baseline freshness fails closed before History preparation if the
certificate does not match the canonical Session state. The general stateless
`ProjectDocument::validate_sequence_replacement` Interface remains available;
it builds the same derived facts from its supplied collection rather than
becoming a second interpretation.

`ProjectAuthoringValidationCertificate::prepare_sequence_replacement` consumes
the candidate and constructs the next outer Sequence-list COW root exactly
once. The returned `PreparedProjectSequenceReplacement` retains the complete
next document and Project certificate; the dependency certificate clones that
same outer root. Only after this semantic ticket succeeds does History prepare
its typed endpoint and footprint descriptors from the ticket's read-only
replacement. History commit is followed by infallible ticket consumption and
installation. Thus validation failure cannot change History descriptor state,
and no validation, JSON conversion, allocation, or footprint discovery occurs
between History commit and installing the paired document/certificate.
When a Timeline edit depends on an Asset Library transaction, the Session may
prepare the same validated Sequence replacement and History record without
installing them. The Asset transaction receives the staged `AssetId`, and an
edit failure rolls it back. After SQLite commit, the prepared Session edit is
installed without fallible work while the Library lock remains held. A
discarded preparation changes neither canonical author state nor Undo/Redo.
Sequence snapshot commits compare the complete canonical `before` content as
well as its revision, so a caller cannot forge same-revision History that would
later Undo to a state that never existed.
Project candidate commits likewise treat every Sequence revision as Session
authority: changed existing Sequences receive the checked successor, new
Sequences receive the initial revision, and unchanged Sequences retain the
canonical prior revision even if a caller supplied a forged candidate value.
After revision and persistence-field normalization, a candidate with no
authored change returns no commit, advances no Generation, and creates no
History entry; an active-Sequence-only change belongs to the navigation
Interface. Real candidates validate the complete Project, rebuild the complete
Project authoring-validation certificate, prove that the declared affected Sequence set equals the
actual body/presence difference, and project before/after
`ProjectRestorePoint` endpoints before History admission; the Session still
installs the complete detached candidate.
UI and execution code receive read-only references or immutable snapshots.
There is no production API for “mutate first, record later”, so an edit error,
validation error, History preparation/accounting failure, or oversize-history
outcome cannot leak a partial canonical state.

The default History budget is 200 commands and 256 MiB across Undo and Redo.
Sequence commands retain typed before/after `AuthoringSnapshot<Sequence>`
endpoints; structural Project commands retain typed
`AuthoringSnapshot<ProjectRestorePoint>` endpoints. A Project restore point
contains Project identity and Project-owned authored fields, canonical Sequence
order/default, the structurally shared Project Gallery, and the structural active fallback, plus exact body-or-absence
state only for affected Sequence identities. It deliberately excludes
`document_revision` and `ProjectMeta.updated_at`; JSON serialization is neither
the endpoint representation nor the restoration path.

Every copy-on-write author allocation has a process-local immutable footprint
descriptor containing its local conservative logical charge and child edges.
One retained-allocation index reference-counts the descriptor graph reachable
from all typed endpoints in both stacks. Shared allocations are therefore
charged once, even when adjacent commands or both endpoint directions retain
them, and a descriptor leaves the cache when its final History reference
reaches zero. History metadata charges the complete inline
`AuthoringHistoryEntry`, one four-word Arc control/allocation allowance, one
logical Undo/Redo Arc slot, description bytes, and affected-Sequence-ID bytes.
The command is already inside the entry and is never charged a second time.
Tests independently cold-recompute this formula and require it to equal the
incremental retained index.

Record preparation uses an overlay over that live index. It adds the candidate
roots before removing branched Redo entries or evicting old entries, which
preserves sharing while calculating the exact post-operation union. It then
reserves every stack, reference-count, and descriptor-cache change and verifies
the complete budget without publishing any of them. Commit first rejects a
stale History revision and then applies the prepared state and footprint plan
once. Oldest entries use `VecDeque` constant-time removal; a new branch reports
discarded Redo entries. An individually oversize edit remains committed but is
explicitly reported as not retained. Because contiguous typed state-endpoint
History cannot safely jump across an unretained committed state, that outcome
also establishes a correctness barrier: all older Undo entries are discarded
and reported
separately rather than being allowed to overwrite the gap. Later retained
commands start a new contiguous Undo segment. This is one History
interpretation, not a delta-command system.

History entry compilation asks `mondrian-core` only for immutable descriptor
roots; it does not rebuild a redundant standalone manifest. A descriptor-cache
hit records the cached root edge without recursively merging that root's DAG.
The retained-allocation index remains the sole exact union and byte authority:
adding or removing an already active root changes only that root's reference
count, while child edges are visited only on a `0 -> 1` activation or `1 -> 0`
release. Repeated edges and shared diamonds therefore retain their exact
multiplicity without storing a flattened closure per endpoint. A cold
allocation subgraph must still be visited once to construct and validate its
descriptors; final release must still visit it once to retire the cache.
Undo/Redo only moves the same retained entry between stacks and does not
recompile descriptors or change the footprint index.

Undo and Redo are project-wide and remain valid while navigating between
Sequences, but preparation preserves the command scope. A Sequence entry is
cloned from its typed endpoint into one detached Sequence, receives a new
monotonic revision, and prepares the same validated replacement ticket without
moving either History stack. The restored Sequence, paired Project certificate,
revision high-water mark, and History cursor cross one commit
boundary; any preparation failure changes none of them. A Project entry first
checks that the current
Project-owned author state/order/default and every affected Sequence body or
absence still match the opposite source endpoint. It then materializes the
target as one complete detached document: current unaffected Sequence
allocations are reused in the captured order, affected bodies/presence and
Project-owned author fields are restored, and the current
`document_revision`, `ProjectMeta.updated_at`, and still-valid active navigation
are preserved. The structural active fallback is used only when the current
target no longer exists. The candidate then receives checked Sequence revisions
and passes complete-document validation. A Project-only restore whose ordered
Sequence bodies, default Sequence, and Project color environment are exactly
unchanged issues a new outer Project certificate while reusing their strongly
anchored validation evidence. Any change to those inputs rebuilds the complete
certificate through the same document rules. This preserves one validation
path without making unrelated Project metadata or defaults traverse every
Sequence body.
Only then is the prepared stack entry moved and the corresponding Sequence slot
or complete document installed.
Exhausted generations/revisions, corrupt snapshots, missing targets, and
validation errors therefore leave the document, Generation, stack cursor,
retained bytes, and History counters unchanged. Opening or replacing a Project
creates a new `AuthoringSessionId`, preventing an old persistence completion or
history entry from targeting the new lifetime.

Large-Project authoring acceptance uses the source-attested schema-10,
protocol-v1 5/30/120-minute matrix. Paired active-heavy and project-heavy
fixtures keep the active Sequence and workload equivalent while adding only
unrelated Project payload, so the gate measures target-Sequence locality. It
exercises interactive edits, structural edits, Sequence and Project Undo/Redo,
snapshot capture, manual save, and autosave through ordinary App and Session
Interfaces.

The deterministic History stream reports active Sequence bytes, unrelated
Project bytes, complete canonical Project JSON, deduplicated retained History
charge, and entry count. It is logical post-state evidence, not transient
allocation, allocator-exact, or process-memory evidence. Native process memory
is an independent stream: each enforced report takes three valid Private
Commit baselines before fixture construction, samples through construction,
operations, and the History-depth probe, then stops the sampler and takes one
final observation. Missing probes, incomplete lifecycle, inconsistent samples,
or absent final/peak evidence fail closed.

Only Private Commit participates in the process-memory gate. The observed peak
must satisfy the 4 GiB absolute ceiling and the active-heavy/project-heavy
delta budgets: 256/384 MiB for CI-light, 512/768 MiB at 5 minutes, 1/1.5 GiB
at 30 minutes, and 2/3 GiB at 120 minutes. Working Set and process-lifetime
resident peaks remain diagnostics and cannot weaken deterministic History
charge.

Reference budget v4 and Locality budget v3 are independent. For every measured
operation, project-heavy median must be at most
`2 * active-heavy median + 5,000 us`, and project-heavy nearest-rank p95 must
not exceed the reference-v4 p95 budget. Every measured mutation must change the
complete structured `ProjectDocument`, retain Undo, restore the normalized
pre-operation document after Undo, and restore the pre-Undo state after Redo.
Only monotonic `SequenceRevision` is normalized. The History-depth probe must
retain and Undo all 200 edits.

One qualifying invocation emits exactly six consecutively ordered
scale/profile reports plus one completion record under one run identity and
one content-addressed, unchanged source revision. Enforced runs require a fresh
durably completed output destination. Missing, duplicate, partial, mixed-source,
overrun, or source-mutated evidence cannot satisfy the matrix. A passing record
applies only to its attested source revision and is not copied into this
architecture document as a permanent implementation result.

`validate_with_color_environment` additionally validates a Sequence against the
Project's exact `ColorEngine`. Mondrian Standard Sequences use the exact
Linear Rec.2020 working identity pinned by the immutable package; Custom OCIO
Sequences use the exact working space pinned by their Project identity.
Application mutation boundaries call this validator before replacing a
Sequence snapshot. Project-environment replacement validates the complete
future-Sequence template and every existing Sequence as one transaction.
Editing-mode presets preserve that space: DCI raster dimensions do not imply a
P3 working-space change.
The persisted `SequenceSettings.color.working_color_space` is a
`WorkingColorSpace`, distinct from
external input and output `ColorSpace` values. Root color contexts carry a
display-referred output identity, while nested contexts carry their parent working
identity so render recursion cannot mistake an internal handoff for a delivery
boundary.
`ProgramColorContext` exposes read-only queries, not authorable fields. Its
closed output representation distinguishes `Encoded` from `Working`, and only
`root_program_color_context`, `nested_render_color_context`,
`for_export_output`, and `for_rendering_view_output` may create or derive one.
Every constructor validates the selected engine/working pair and output intent.
Rendering-View presence is the authority for the reported tone-map state, so
invalid View-without-tone-map and tone-map-without-View combinations cannot
exist between validation and execution.
Sequence validation rejects scene-linear and scene-Log source identities as
presentation outputs even if a project file is authored outside the UI; the
sequence output must be one of the display-referred SDR/HDR identities. This
does not remove export's separate, explicit professional Log intermediate path.

The Project owns a complete `new_sequence_defaults` template. Project creation
copies it exactly into the first Sequence; later Sequence creation does the
same. Changing that template affects future Sequences only and never becomes a
runtime fallback for an existing Sequence. The default new Project uses
Mondrian Standard, Linear Rec.2020 and a scene-referred workflow. An explicit
DisplayReferred workflow remains available as a technical colorimetric bypass.
Project `ColorEngine` alone selects Mondrian Standard, ACES, or Custom OCIO;
the Sequence workflow does not duplicate that mode selection.

`SequenceSettings.delivery.bit_depth` and `video_range` are the Sequence-level
delivery defaults. They do not force every export of the
Sequence to use one representation: a typed `ExportPreset` may follow either
default or provide an explicit bit depth/range. Export admission resolves that
choice together with codec profile and chroma sampling before execution.
Twelve-bit delivery is currently reserved for ProRes 4444/4444 XQ. None of
these values describes the float working space or renderer-to-encoder pipe
precision; those are derived execution contracts and are not persisted as
editorial pixels.

`SequenceColorSettings` has no engine, override, or inheritance flag. Its three
deep responsibilities are `working_color_space`, `input` (missing-metadata and
per-media automatic tone-map policy), and `program_output` (workflow, target,
and output tone-map policy). `SequenceDeliveryDefaults` separately owns encoded
range/bit-depth defaults and authored HDR metadata. Machine-local Viewer display
policy belongs outside author data. Nested processing belongs to the
parent-to-child Clip placement edge, not either Sequence.

When `static_hdr_metadata_policy` is `WriteAuthored`, `SequenceSettings`
requires complete typed ST 2086 mastering-display and CTA-861.3 content-light
payloads. `Omit` is the default. The policy never means source passthrough;
these values describe the finished sequence delivery. Validation
rejects invalid rationals, impossible CIE xy coordinates, unordered mastering
luminance, and non-positive or unordered MaxCLL/MaxFALL values at the persisted
domain boundary. Output-View-specific content-peak checks remain an export
responsibility because they depend on the exact Project color engine.

`root_program_color_context(ProjectColorEnvironment)` combines the Project
engine with Sequence semantics and carries the one typed
`OutputTransformIntent` shared by preview Program pixels and scopes. Media
requests derive a narrower `MediaInputColorContext` using the individual render
plan's `auto_tone_map` value; Program Output tone mapping never enters a media
decode/cache key. Local monitor adaptation is resolved after Program Output and
does not create another Sequence context. Export either follows the Program
context or resolves an explicit `ExportColorTarget`; it never mutates the
Sequence to obtain a different deliverable.
Nested construction consumes the already validated parent context rather than
separate caller-supplied engine/output fields. Preserve-child mode validates the
child working space against that exact engine; force-parent mode inherits the
parent working/workflow semantics. Both produce only a colorimetric
parent-working-space endpoint, so recursive evaluation cannot turn an internal
frame into a Program or delivery boundary.
An ordinary display-referred SDR context remains `Colorimetric`; a
scene-referred or explicitly tone-mapped Mondrian Standard boundary resolves to
the fully pinned `MondrianStandard { package }` product intent. ACES carries its
preset and Custom OCIO carries only a target-qualified `CustomOcio` intent; the
engine identity owns the corresponding display/view/output-endpoint binding.
No resolved display/view strings are stored beside the intent, so contradictory
context state is unrepresentable. A Custom target absent from the pinned output
binding set fails sequence validation before render planning. This selection is
independent from the renderer's CPU/GPU execution backend so a backend change
cannot silently change project color science.

Standard output resolution is target- and package-specific. Current-package SDR
sRGB/Rec.709/P3/Rec.2020 contexts select `Mondrian Standard SDR v2`; a project
that explicitly pins the legacy v2 package continues to select
`Mondrian Standard SDR v1`. Rec.2100 HLG and PQ contexts select
`Mondrian Standard HDR 1000 nits v1` under their respective OCIO displays.
Core resolves that target-specific view from the typed intent when renderer
constructs a Program Output boundary, so the target transfer function
changes only the display encoding and never selects a second HDR picture
formation.

The SceneReferred Standard Program Output selector exposes only the six targets
with exact versioned package Views: sRGB, Rec.709, Display P3, Rec.2020 SDR,
Rec.2100 HLG, and Rec.2100 PQ. Rec.601 PAL/NTSC remain supported source
interpretations and explicit DisplayReferred colorimetric outputs; they are not
misrepresented as Standard rendering Views. Domain validation resolves the
effective typed output intent against the selected package, so an externally
authored unsupported Standard target fails before render planning.

ACES uses the same typed-intent validation boundary. A sequence carries the
immutable ACES preset until its requested output target is resolved, rather
than materializing the preset's default Rec.709 View for every target. The
official Studio preset supports sRGB, Rec.709, Display P3, HLG, and PQ; the CG
preset omits HLG, and both omit Rec.2020 SDR. Unsupported combinations fail
sequence validation instead of producing a differently encoded signal with
contradictory delivery metadata.

## Track

`Track` owns an ordered copy-on-write `AuthoringList<Clip>` and track-level state:

- `track_type`: Video, Audio, Subtitle
- `height`
- `is_muted`, `is_locked`, `is_visible`
- `blend_mode`
- animatable `track.opacity`

Video tracks use visibility and opacity. Audio tracks persist mute; solo is a
transient audition overlay outside the canonical author snapshot. UI must not
show speaker controls for video tracks or visibility controls for audio tracks
unless a future explicit domain feature is added.

Track order is author state, but a projected numeric index is not author
identity. Reorder requests therefore use `TrackRelativePlacement::Before |
After(TrackId)`. `Sequence` resolves the moving Track and anchor against its
current canonical lists, requires both identities to have the same media kind,
and rejects missing, cross-kind, and self anchors before mutation. An already
satisfied relation returns `false`, detaches no Track list, advances no
Sequence revision, and creates no History entry. A real reorder preserves the
Track allocation and every Clip/Audio Program reference, then normalizes the
display names once. Video display order may be reversed by a Timeline Adapter,
but that Adapter must lower the gesture to this canonical author-order relation
before dispatch; the domain Interface never accepts a display index.

Audio authoring keeps the Timeline Track as the editorial container and keys
its Track Mixer Channel state by the same `TrackId` inside the Sequence-owned
Audio Program. An audio Clip owns placement-local `AudioComponentEdit` values;
their Track and Sequence range are always derived from the owning Track/Clip.
They bind to Sequence-owned `AudioProcessingScope` values for Clip-level
processor continuity. The visual `Clip.effects` vector is not an audio rack.
Rack order and Processor Instance identity are author semantics and cannot be
collapsed into an aggregate gain or array-index address during compilation.
Track creation/removal updates the keyed mixer state and default route in the
same Sequence mutation. Validation rejects a snapshot when the two sets differ.
See [Audio Pipeline](audio-pipeline.md) for the author/compiler boundary.

Placement-local controls enter through one `AudioComponentEditRequest`
Interface addressed by `(TrackId, ClipId, AudioComponentEditId)`. Its closed
mutation algebra covers enabled state, unautomated volume/pan, both unary fades,
logical source selection, and complete
`Standard | Explicit(AudioChannelMixMatrix)` mapping replacement.
One coefficient operation carries expected source/destination layouts and fails
if the explicit matrix changed since inspection; the candidate then rebuilds
the complete canonical sparse matrix exactly once.
Inspection returns the owning canonical Clip, Component, Sequence-owned
destination layout, and Track-lock blocker. Source mutation validates the
Clip/source-kind invariant and duplicate media Component selection inside the
same Audio Program candidate; recoverable Asset-catalog or child-Output
membership remains an application Adapter concern. Static volume/pan cannot
overwrite active automation, and an explicit matrix whose destination differs
from the Sequence layout is rejected by complete Audio Program validation. The
Implementation commits only the validated candidate and reports canonical
no-op without a revision.

Processor topology, bypass, and unkeyed parameter authoring enter the atomic `AudioProcessorRackEditRequest`
Interface. Its address is either one `AudioProcessingScopeId`, or the typed
pair `(Track | Bus | ProgramOutput, PreFader | PostFader)`; invalid combinations
such as a post-fader Processing Scope cannot be represented. Insert and reorder
use `End` or `Before(AudioProcessorInstanceId)`, never a transient array index.
Remove, bypass, and unkeyed parameter edits address stable Processor and
Parameter IDs. Keyed parameter edits enter the unified
`AudioAutomationEditRequest` Interface rather than widening the Rack algebra or
replacing a UI-cached whole curve.

Read-only product projection enters through the paired
`inspect_audio_processor_rack` Interface. It resolves the typed address,
returns the canonical Rack order, counts Processing Scope bindings, and reports
the exact Track-lock blocker from one immutable Sequence snapshot. The mutation
path consumes this same admission result before detaching the copy-on-write
candidate. Inspector, Mixer, scripting, and Headless adapters therefore cannot
grow separate interpretations of shared-Scope locks or Channel Strip ownership;
an invalid address remains a typed error rather than disappearing from UI.

Input trim and fader are normative Channel Strip stages, not generated Gain
Processors. Their separate `AudioChannelStripEditRequest` Interface addresses a
typed Track, Bus, or Program Output owner and performs exact static-stage
operations. Read-only inspection distinguishes invalid owner identity from a
valid but locked Track. Static fader editing fails while its exact Sequence-time
automation is authoritative, and removing the final key canonicalizes the curve
back to the strip's static fader. Track mute remains on the Timeline Track and
solo remains a transient audition overlay, preventing one Mixer surface from
creating parallel signal-state authorities.

Bus and Route collections are likewise not public mutation surfaces.
`AudioRoutingEditRequest` is the sole authoring Interface for Bus lifecycle,
typed Route endpoints, enabled state, static send level, and stable
Route identity. Principal paths and parallel sends are the same `AudioRoute`
type. Processor sidechains remain a distinct
`AudioProcessorSidechainRoute`: the source is the same stable Track/Bus port,
but the destination is one strong Processor Instance identity plus a bounded
definition-owned auxiliary bus key, never a main summing endpoint. The Routing
Interface creates, rewires, enables, gains, and removes these edges; their
Sequence-time gain curves use the same `AudioAutomationTarget::RouteGain`
authority. Bus deletion names its strong-reference disposition explicitly; a
disconnecting delete removes the Bus and every incident Route in one candidate,
while reject-if-connected preserves all state. Track locks protect every Route
sourced from that Track, including a Route removed indirectly by Bus deletion.
Sidechain targets are strong references, and Sequence duplication rekeys both
their Route and Processor identities. Full candidate validation remains the
authority for instantaneous cycles across main and sidechain dependencies,
including disabled edges.
For bulk product menus, `inspect_audio_route_candidates` validates existing
addresses once and returns a snapshot-local reachability inspection. It applies
Track locks and treats enabled and disabled Routes as structural edges, so
callers can test many additions in constant time without copying the Sequence
or recreating Routing rules. This projection is advisory for interaction;
commit-time complete Audio Program validation remains authoritative.

`inspect_audio_mix_buses` projects canonical Bus deletion dependencies in one
main-route and sidechain traversal. Single-Bus inspection and removal admission
share its implementation. Both pre/post-fader processor targets and Bus sources
count, including disabled retained routes; an edge incident at both ends counts
once. The existing source-Track lock policy remains authoritative. Mixer deletion
controls consume these domain facts rather than reproducing dependency or lock
rules; invalid dependency addresses disable deletion with an explicit reason.

All audio keyframes use one additional Timeline Interface:
`AudioAutomationTarget` closes over Component volume/pan, Processing Scope input
gain, Channel Strip fader, Route gain, and Processor parameter addresses.
`inspect_audio_automation` returns the exact `AuthoringTimeDomain`, schema range,
curve/default authority, and lock blocker. `AudioAutomationEditRequest` then
upserts or removes one stable `KeyframeId`, or clears explicitly, in one
validated candidate. Component keys are Component-edit-local, shared processing
keys are Scope-local, and mixer/Route keys are Sequence-local; a UI-normalized x
coordinate is never persisted. Removing the last key from an optional semantic
curve canonicalizes to its retained static value. This is the only keyed audio
write path; Rack, Channel Strip, and Routing Interfaces do not duplicate it.

The Implementation clones a structurally shared Sequence candidate, admits
Track locks, resolves the address, performs the local mutation, and validates
the complete Audio Program before replacing its input. A Track Rack edit is
blocked by that Track's lock. A Processing Scope edit is blocked when any Clip
binding to that shared Scope belongs to a locked Track, because the edit would
change every binding's authored processing definition. Bus and Program Output
Racks have no invented Track lock. Duplicate Sequence-wide Processor identity,
stale placement anchors, missing parameters/keyframes, automation time
collisions, and invalid definition schemas fail without partial mutation. A
canonical no-op returns `changed = false`, so the Authoring Session does not
advance revision, dirty state, or History.

This Module is platform-independent author logic. Windows, macOS, Linux, and
Headless products submit the same request and consume the same persisted Audio
Program; native plugin or audio-device Adapters cannot reinterpret Rack order,
identity, locks, or automation.

## Clip

`Clip` is one Timeline placement, never an Asset or Sequence definition. It
owns one placement range, one closed `ClipSourceTimeMap`, a stable
`clip_time_in`, transform, visual effects, masks, optional link-group
membership, blend mode, and placement-local audio Component Edits. Its content
is one closed `ClipContent` payload:

Picture transforms use one explicit authoring-space contract:
`T(position) * R(rotation) * S(scale) * T(-anchor)`. Anchor is measured in
full source-authoring pixels; position is the canvas-pixel coordinate where
that anchor is placed; scale is independent and unitless on X and Y. Decode
quality, proxy extent, Viewer zoom, and Preview output extent never mutate
these values. Product auto-fit sets anchor to source center, position to canvas
center, and one uniform `min(canvas/source)` scale. Equal source and canvas
extents therefore produce 100% scale and the identity matrix, filling the
canvas exactly.

Visual-effect insertion accepts a complete `EffectNode`, not only an
`EffectType`. The effects domain owns registered definitions and canonical
parameter defaults, while Timeline owns placement, ordered instance storage,
instance namespacing, and identity. Product commands therefore construct an
instance with the currently bound definition before calling
`Clip::add_effect_node`. Timeline neither depends on the
execution registry nor creates an empty parameter bag that compilation would
later guess how to repair.

The Clip owns Effect-chain ordering as stable relative identity, not snapshot
indexes. `EffectRelativePlacement::Before/After` names both the moving
`EffectId` and its anchor; missing or self-referential identities are invalid,
and an already-adjacent relation returns no change before an author transaction
is allocated. Parameter writes similarly arrive as a stable
`AnimationParameterAddress`; Timeline resolves the current path only inside the
owning Effect instance.

- `Media { asset_id, interpretation }`
- `AdjustmentLayer { asset_id }`
- `NestedSequence { sequence_id }`
- `SolidColor { asset_id, color }`
- `BasicTitle { title }`

The variant is the single source of truth. There is no parallel `kind`,
`asset_id`, nested ID, interpretation, or solid-color field that can describe a
contradictory Clip. Current-schema deserialization rejects legacy or unknown
parallel fields. Constructors create only the identity required by the chosen
variant; for example, a nested placement does not manufacture a fake Asset ID.
Callers must also choose the identity they mean: `library_asset_id()` addresses
Media, Adjustment Layer, and Solid Color records in the Asset Library, while
`media_asset_id()` returns only file-backed Media dependencies. There is no
generic `asset_id()` because treating a generated library identity as a file
dependency made valid Solid Color/Adjustment exports fail as offline media.

Every value returned by `library_asset_id()` is a strong Project-contained
Asset record reference. Removing an item from the Library panel retires only
its visible membership and cannot remove this Clip, an inactive/nested
Sequence placement, Transition relation, audio edit, or a History endpoint.
The retained row continues to provide its exact expected contract and
recoverable binding. A missing row is structural invalidity and must never be
manufactured into an offline-media placeholder.

Every Clip-owned visual processor uses one exact Clip-local author coordinate:
Transform, Opacity, visual Effects, Masks, and generated visual content.
Sequence evaluation maps
`clip_time = clip_time_in + (sequence_time - position)`. Moving the placement,
slipping the source, or changing the source time map preserves
`clip_time_in`; trimming the in edge, splitting, or creating a right-hand
overwrite fragment advances it by the removed placement duration. Source time
is separately derived through `ClipSourceTimeMap` and controls only
media/nested sampling. The current closed `Constant` variant stores exactly a
`source_origin`, an exact `TimeScale`, and its `SourceSamplingBoundary`:
positive and negative scales require `Covering` and `StrictPredecessor`
respectively; a zero-rate hold retains whichever boundary selected its captured
picture. The source coordinate at
the exclusive placement end is always derived as `map(duration)`; no mutable
`source_out` or parallel speed field is persisted. For reverse sampling,
`source_origin` is the first sampled coordinate rather than the minimum of an
interval, and the derived terminal boundary may be earlier. This prevents
placement, source selection, and visual processing from becoming accidental
competing authorities.

`Clip::intrinsic_parameter_bag()` is the sole read-only projection of
persistent parameter instances owned directly by the Clip. It includes the
Clip Transform and definition-backed generated content such as Basic Title,
but excludes Effect and Mask child owners plus synthetic Blend Mode and Solid
Color projections. Every returned `AnimationParameterAddress` is stable across
projections. App authoring resolves a value gesture against this bag before a
candidate exists; a mutable property path is selected only after stable owner
and `ParameterId` identity resolve. A non-empty multi-parameter gesture is one
transaction, and any stale/duplicate/type-invalid member rejects the complete
gesture.

Interactive authoring uses `Clip::clamped_visual_author_time()` as its one
boundary policy: Sequence time is clamped to the closed placement extent and
then mapped into Clip-local visual author time. This protects a gesture that
arrives beside a concurrent seek or placement edit without changing the
half-open membership semantics used by render evaluation. If the target
property has animation enabled, a value write edits the complete existing key
by `KeyframeId` or creates one at that exact author time; it never writes an
invisible static fallback under an authoritative curve.

Future variable time remapping must add a validated closed
`ClipSourceTimeMap` variant with exact segment ordering, continuity,
source-boundary, and inverse/ambiguity semantics. Ordinary parameter automation
cannot stand in for this domain transform, and compatibility fields cannot be
added beside it. Author transaction validation checks placement, Clip-local,
and complete source-map arithmetic before a snapshot may commit.

The constant-retime operation accepts an explicit complete Clip target set and
changes only the canonical source-time map. A signed nonzero rate preserves
placement, Timeline duration, `clip_time_in`, and audio edit origins. When its
sign changes, the new origin is the old exclusive terminal boundary, so the
same half-open source span reverses instead of jumping to another span. Reverse
evaluation emits a `StrictPredecessor` target; forward evaluation emits
`Covering`. A picture-hold first resolves the complete target visible at one
in-range Sequence time and installs a zero-rate map retaining both its exact
time and boundary. All targets, finite source extents, and Track locks are
validated before any Clip changes. The App product adapter may atomically
expand the complete link group for signed rate; hold is deliberately video-only
because repeating one audio sample is not a valid audio freeze. A no-op, zero
rate, stale identity, partial/locked link group, out-of-range reverse origin,
or unresolved source extent creates neither mutation nor History entry.

A file-backed still is not another `ClipContent` variant. The Asset Library
classifies the physical source as `StillImage`, while `Clip::new_still_image`
creates ordinary `Media` content with one explicit zero-rate
`ClipSourceTimeMap`; its derived terminal boundary equals `source_origin`. Its
Timeline duration is therefore independent of
source duration, out-trim may extend it, and every evaluation samples the same
source instant. Moving, splitting, nesting, effects, Alpha, Preview, and Export
continue through the normal Media path. A probe that proves multiple picture
frames remains `Video`; an unknown frame count also fails closed as `Video`.
Classification never infers single-frame semantics from the filename alone.

`BasicTitle` is a fifth content type, not a synthetic Asset and not an Effect.
Its closed definition-backed Property Bag owns text, exact requested font
family/weight/style, font size, working-linear fill, tracking, line height, and
horizontal/vertical alignment. Font size, fill, tracking, and line height use
the ordinary exact automation model in Clip-local visual time; discrete text,
font, and alignment values remain static until the product defines an explicit
discrete-edit workflow. Unknown, missing, removed, type-divergent, or
out-of-contract properties are rejected before an author snapshot commits.

New Linux Basic Titles explicitly author `Noto Sans CJK SC`, which covers the
default Chinese title text. This is a concrete font dependency, not permission
to substitute fonts: a missing family or undeclared glyph fallback still fails
closed in the shared Preview/Export rasterizer. Existing projects retain their
authored font family.

The Sequence `title_safe_margin` is a total width/height fraction: `0.20`
means 10% per edge. Both action/title safe margins must be finite and in
`[0, 1)`, so persisted settings can never yield NaN layout or consume the
complete canvas. Title creation prefers the selected free unlocked video Track,
then the topmost free unlocked Track; only when none is available does it add a
Track. Adding that Track and placing the title is one author transaction and one
Undo step.

Copy, paste, razor, overwrite-created fragments, and Sequence duplication fork
every addressable placement identity: Clip, Effect, Mask, visual animation
tracks/keyframes, and the corresponding audio aggregate identities. External
references such as Asset ID or nested Sequence ID remain references. Sequence
duplication additionally remaps Track-keyed routes, Transition endpoints, and
link groups, producing a disjoint author graph rather than two aggregates that
share mutable instance identity.

Precompose is a structural Project transaction because it replaces one parent
Sequence and creates one nested Sequence atomically. Its candidate construction
is owned by the deep `timeline_precompose` Module. Product availability and
execution share one read-only plan that resolves every requested stable Clip
identity, expands complete Link Groups, validates every participating Track
lock, and fixes exact child-local geometry plus parent replacement Tracks. A
stale or partially resolvable identity set fails as a whole. Candidate
construction must preserve copy-on-write locality: only Tracks containing a
selected placement may detach their Clip lists. Post-edit compaction first
derives singleton link groups, invalid visual/audio Transitions, and unreferenced
audio processing scopes through shared reads; it enters mutable COW storage only
when that exact collection contains something to remove. A no-op compaction
therefore preserves every Track, Clip, Transition, and Scope allocation identity
instead of making History retain a second copy of an unaffected long program.

### Link Groups

`Clip.link_group: Option<ClipLinkGroupId>` is set membership, not a pair pointer.
A group may contain two or more video/audio placements and supports imported
multi-component media without inventing chains of pair links. Selection and
structural commands expand from any member to the complete group, validate all
source and destination Track locks before mutation, preserve member-relative
time, and reject a move that would put any member before Sequence zero. Razor
forks one group for the right-hand pieces. If overwrite trimming/splitting
breaks the synchronization promise, affected fragments leave the group rather
than retaining a misleading relationship. Singleton groups are compacted after
structural edits and rejected at the persisted boundary.

Explicit Link/Unlink uses the `clip_linking` Module and stable Clip IDs. Its
Interface assesses the group-expanded request without mutation and applies it
to a cloned Sequence before replacing live author state. Linking an existing
group with unlinked Clips retains that group's identity; merging two or more
existing groups creates a fresh identity so no input group arbitrarily becomes
the survivor. Unlinking any member clears its complete group. A locked Track,
stale Clip ID, insufficient new membership, or final author-validation failure
rejects the entire operation. A request that would not change membership is
reported as a no-op and the App must not create an Author Transaction for it.

Product operations over the current selection enter the deep
`timeline_selection_edit` Module through one closed `TimelineSelectionEdit`
Interface. Link/Unlink, Trim-to-playhead, Roll-to-playhead, frame Slip/Slide,
and batch Enabled changes carry no copied selection or Track projection. The Module resolves the
latest stable Clip IDs and playhead, retains primary-first selection order for
anchor-sensitive edits, expands complete Link Groups where the structural edit
requires synchronized placement changes,
prepares the complete lock/geometry/no-op result, and only then invokes one
Author Transaction. Structural availability and execution reuse the same
domain preparation. The App captures admitted media extents when execution
would extend a source window; availability does no Asset Library I/O. Selection Trim uses the primary member as the linked
group anchor and preserves every member's exact pre-existing edge offset. A
locked unselected Link Group member therefore blocks the complete Trim, while a
repeated Enabled value returns
`ActionNotExecuted` without advancing Author Generation or History.

### Insert Edit

Professional Insert is a single `InsertEditRequest`, not a collision mode.
The request contains one exact Sequence-time boundary and duration, fully
authored target placements, an explicit set of ripple Tracks, and explicit
policies for Sequence-time automation, intersected Transitions, and
playhead/In/Out coordinates. Track Targeting and Sync-Lock controls are editor
state that compile into this request. They are not persisted on `Track`, do not
affect rendering, and cannot become hidden inputs to Headless execution.

`apply_insert_edit` clones the Sequence, preflights the complete request, and
publishes the candidate only after author-identity and Audio Program validation.
Every target must be in the ripple set and every participating Track must be
present and unlocked. The operation splits each crossing Clip at the exact
boundary, advances the right fragment's Clip/audio local origins, moves whole
downstream Clips by the exact inserted duration, and then places the requested
content inside the opened interval. A split preserves only the original outer
audio fades: the left fragment keeps fade-in, the right keeps fade-out, and no
new fade is invented at the cut.

An existing link group may be transformed only when every member participates
and has the same temporal class (before, crossing, or downstream). Crossing
members receive one fresh right-hand group; a partial Track scope or unequal
classification fails the whole edit. New linked placements must form a complete
new group and cannot alias an existing group. This conservative rule supports
ordinary linked picture/audio and refuses J/L-edge cases whose synchronization
meaning has not been explicitly resolved by the editor.

Transitions wholly before the boundary remain fixed. A Transition whose
endpoints are wholly downstream on participating Tracks moves by the same exact
duration. Any Transition touching the insertion cut or a split endpoint cannot
retain its geometry and therefore either rejects the operation or is removed
only under `RemoveAffected`. Video Transition properties remain Transition-local
when their owner moves; Audio Transition intervals are Sequence-local and move
with their endpoints.

Sequence-time automation has two explicit modes. `PreserveSequenceTime` leaves
keys at absolute time. `FollowEditorialContent` shifts video Track opacity,
audio Track channel-strip/rack automation, and Routes sourced from a shifted
Track. A Bus follows only when every authored input follows; a Program Output
does the same, while a semantic projection follows only when every audio Track
participates. This ownership closure prevents a mixed Bus from arbitrarily
choosing one input's timeline. Clip Component and Processing Scope automation
is already local and moves through Clip placement/local-origin mapping rather
than having its keys rewritten. Navigation/range coordinates independently use
`PreserveSequenceTime` or `FollowEdit`.

The application Asset Adapter validates exact source intervals against the
requested admitted picture and logical audio-component durations. Insert,
drag/drop overwrite and staged file placement share the same prepared Asset
source and Clip construction. Full placements retain each stream's own exact
duration; no destination-frame rounding extends the physical media. Explicit
source intervals fit every requested component. A newly inserted source
window anchors Clip-local author time and its new audio scopes at the selected
in-edge so later trims can restore preceding source handles without shifting
existing samples. App resolves target/ripple Track IDs and Asset evidence,
then publishes the complete placements in one AuthoringSession transaction.
A linked insertion advances Author Generation and Sequence Revision once and
is one Undo step. The Source monitor lowers its half-open selection once into
this same Asset Adapter. Its first targeted Track of each available media kind
receives the source; the existing Target/Sync-Lock closure independently
controls Insert ripple. Unmarked A/V selects the common source extent; an
explicit interval must fit the addressed components. Still-image selections
carry a hold duration and a zero physical source origin. PushForward remains the local overlap mode.

### Cut and Overwrite Edits

Split, Roll, Slip, Slide, and edge Trim are owned by the `cut_edit` Module as
typed requests over exact `TimelineTime`; the App Adapter lowers frame-grid
pointer gestures once at its seam and never reimplements the arithmetic. Split
keeps the left identity and forks fresh placement-local identities for the
right fragment, clears the fragments' inner fades so a razor cut can never
leave a dangling half-fade at the cut, and clears the right fragment's link
group so multi-member regrouping stays an explicit caller decision. Roll
chooses an adjacent cut and resolves the linked endpoints together. An explicit
pointer Roll fixes the captured Clip edge regardless of the eventual pointer
position. Slip and Slide capture the selected Clip references before pointer
motion. The App resolves those references once into stable identities and
rejects a changed Authoring Session, Sequence, generation or frame grid before
committing. The widget projects the requested displacement and the same exact
source-bounded cut transaction resolves the admitted mutation on release.
Slide
moves selected adjacent runs and trims their outer neighbours against the
original placement state. Both use the same edge-motion bounds as ordinary
Trim: exact affine source mapping, admitted source extent, minimum duration,
and authored audio-scope origins. Linked members share one displacement;
an incompatible or locked neighbour rejects the group. Slip moves only the
source window, preserving reverse and held-sample ownership and the common
source displacement of linked Clips. Generated or fixed content has no
time-varying source to Slip. Offline media may retain its admitted window;
unproven source expansion is unavailable. Prepared replacements publish in a
single Author Transaction, including source validation of surviving Transitions.
Ordinary edge gestures also stop at adjacent placements.

Overlap admission for drops, moves, and paste lives in the `overwrite_edit`
Module. `ClipOverlapMode::Overwrite` subtracts the merged focus ranges from
every non-focus Clip, forking a fresh identity only for a right-hand survivor
of a middle cut and clearing link groups on cut fragments; `PushForward`
shifts later content without cutting it. These functions mutate only the
detached authoring candidate and never touch playback, persistence, or media
state; all of them advance Author Generation exactly once through the ordinary
transaction seam.

Direct Asset placement is a separate closed Product intent because it does not
open program time. Its payload contains `AssetId`, stable `TrackId`, and one
explicit `FramePosition`. The `timeline_asset_placement` Module checked-converts
the coordinate and requires an exact round trip on the active Sequence grid,
then re-resolves Track kind/lock and Asset compatibility from current state.
There is no caller-supplied video/audio flag and drag/drop does not own a second
authoring implementation.

### Direct Clip Gestures

Direct Move and edge Trim enter the App through the closed
`TimelineProductAction` Interface. Move carries only `ClipId`, target `TrackId`,
and `FramePosition`; Trim carries a non-empty Clip identity set, edge, and
`FramePosition`. The external codec denies unknown fields and no payload may
copy video/audio kind beside a stable Track identity. The
`timeline_clip_gesture` Module is the sole Adapter from those product values to
the internal frame-grid edit Implementation. The sibling `timeline_position`
Module owns the shared nonnegative exact-time conversion and distinguishes
semantic nearest-grid lowering from exact-grid admission; Playback, semantic
Actions, and direct Asset placement reuse that policy without depending on the
Clip gesture Implementation.

The Module converts input-grid position to exact `TimelineTime`, rejects
negative or invalid time, and lowers once with nearest rounding on the current
Sequence grid. It then re-resolves current Clip placement, Track kind and every
source/destination lock. Move expands the complete Link Group, applies one exact
`TimelineTime` delta so sample-accurate member offsets survive, preserves the
same-kind Track-index delta, uses checked arithmetic,
and rejects the whole request when any linked destination is absent or outside
its Track set. It never clamps one member onto a different Track. Conflict
resolution runs on the transaction candidate with the complete moved focus set
before author validation and publication.

Bulk Trim rejects every stale requested identity before resolving groups. The
first explicitly addressed member of each Link Group is its anchor; later
requested members already claimed by that group do not replace it. Independent
unlinked or grouped roots each derive one requested exact edge delta from their
anchor. The Module intersects every member's legal delta range, including the
one-Sequence-frame retention policy plus non-extending ordinary media versus
extensible holds, clamps once against that common interval, and applies the
resulting `TimelineTime` delta to all corresponding edges. Different member
durations therefore stop at the most restrictive legal boundary without
collapsing sample-accurate or existing J/L offsets. Creating or independently
changing a J/L offset remains a separate
Product policy, not an implicit side effect of synchronized Trim.

All changed Clip values, source origins, Clip-local times, and native-audio
placements are prepared without mutating live author state. One locked member,
invalid boundary, or failed candidate validation rejects the complete gesture.
Product no-ops return `ActionNotExecuted`, so Author Generation, Sequence
Revision and History advance exactly once only for a real accepted gesture.
Internal callers that already own a Sequence-grid frame reuse the same
preparation and commit Implementation rather than reconstructing the edit in UI
or command routing.

### Lift and Extract Range Edit

Lift and Extract share one UI-independent `RangeEditRequest`. Its Interface
contains a positive half-open Sequence-time range, an explicit
`content_tracks` set, an explicit `ripple_tracks` set, and independent
automation, Transition, and navigation policies. It contains no selection,
panel, or workspace state. Lift removes only content intersecting the range
and requires an empty ripple set. Extract removes the same content and closes
the exact duration on every ripple Track; every content Track must therefore
also be in the ripple set.

The authored work range and the structural request remain distinct. Sequence
In/Out points are canonical `TimelineTime` author state. A ruler gesture enters
the closed `TimelineProductAction` Interface as a `FramePosition` containing
both frame index and evaluation time base; the App lowers it exactly once and
never interprets a bare integer on the active Sequence grid. Set and Clear
revalidate current author state before mutable access, so repeated values are
`ActionNotExecuted` and create no Author Generation or History entry.
`ApplyRangeEdit(Lift | Extract)` carries product intent rather than a copied
work-range/Track snapshot: at dispatch, the App reads the latest In/Out and
open-Session Target/Sync-Lock policy and builds the complete deterministic
`RangeEditRequest`. Headless callers that already own an explicit request use
the domain Interface directly; Widgets never construct content/ripple scope.

Track Targeting and Sync-Lock remain editor-session policy. The App Adapter
resolves Target-enabled Tracks into `content_tracks`, and resolves the union of
Target-enabled and Sync-Locked Tracks into the Extract ripple set. A
Sync-Locked but untargeted Track may move whole placements at or after the
range end when its range is empty. If any of its Clips intersects the removed
range, Extract fails with `ProtectedRippleContent` instead of silently cutting
untargeted content, leaving a hole, or expanding Targeting. Lift ignores
Sync-Lock because it does not change program time. Missing Tracks, empty
content scope, locked participants, or contradictory scopes fail before the
live Sequence changes.

The `range_edit` Module classifies every Clip relative to the same exact
half-open interval. Content wholly inside is removed; edge intersections trim;
a spanning placement is split into two survivors. The left survivor retains
the original Clip and link identities. The right survivor receives fresh
placement, audio-edit, visual-property, effect, mask, and keyframe identities,
advances source/Clip/audio local origins by the removed in-side duration, and
keeps only the original outer fade. Extract then shifts the right survivor and
all wholly downstream placements by the exact range duration; Lift leaves
their Sequence positions unchanged. The shared private `clip_fragment` Module
owns these placement/local-time rules for Insert, Lift, and Extract so the
three structural operations cannot develop different split semantics.

Link groups use the same conservative coherence rule as Insert: all members
must receive one temporal transform class. A partial scope, protected
Sync-Lock member, or unequal before/inside/edge/downstream outcome rejects the
whole edit. When every member spans the range, corresponding right fragments
share one fresh group identity. This preserves ordinary linked picture/audio
and deliberately fails closed for offset J/L-edge cases whose post-edit link
meaning is not yet explicit.

Transitions wholly before the range remain fixed. Transitions wholly after an
Extract move by the exact duration only when both endpoints participate in
ripple; wholly downstream Lift Transitions stay fixed. A Transition whose
endpoint or interval is cut is either rejected or explicitly removed according
to request policy. The same rule applies to Sequence-local Audio Transitions;
final strong-reference validation prevents a removed Clip or Component Edit
from leaving a dangling relationship.

`PreserveSequenceTime` leaves Sequence-owned automation untouched.
`FollowEditorialContent` removes keys in the half-open interval and shifts keys
at or after its end on every rippled Track. The shared
`sequence_time_edit` Module then applies the same complete-input ownership
closure used by Insert to Track channels, Routes, Buses, and Program Output.
Clip/Component/Scope-local curves are not rewritten because their owner-local
origin changes with the surviving placement. Automation edits preserve stable
key identities and validate the complete candidate before publication.

The App executes either operation through one Sequence-scoped Author
Transaction, prunes stale selection only after commit, seeks to the collapsed
range start, and reports one Undo step. Availability uses a read-only structural
assessment over Track scopes, locks, protected intersections, link groups, and
the same Transition disposition function used by execution; it does not clone
and trial-edit the complete Sequence during each UI model rebuild. Execution
then performs the full candidate transform and final automation, audio,
identity, and strong-reference validation before publication. Window
enablement therefore catches deterministic structural blockers without putting
an O(complete author snapshot) clone on the interaction path, while direct and
Headless callers still receive exact execution failures.

### Video Transitions

A visual Transition is a Sequence-owned, typed two-input author entity. It has
a stable `VideoTransitionId`, two strong Clip endpoints, one exact Sequence-time
range, a built-in or external definition identity, a complete Property Bag, and
explicit enabled state. It deliberately does not persist `track_id`: endpoint
Track membership is derived from the two Clips, preventing two authorities from
disagreeing.

Validation requires distinct endpoints on the same video Track, exact adjacent
edit geometry at one shared cut, a non-empty range that covers that cut and is
contained by the two placement ranges, a unique endpoint pair, valid properties,
non-adjustment endpoints, and non-overlapping Transition ranges on one Track.
The last rule removes otherwise undefined simultaneous three-input evaluation
around a short middle Clip. Structural edits either preserve those facts or
remove the now-invalid Transition before commit; invalid persisted graphs are
rejected instead of repaired during open.

`VideoTransition::source_demand` maps the complete Transition interval into
both source domains without clamping. A media/nested Adapter must supply probed
source extents to `validate_source_extents`; insufficient handles fail closed.
The author model therefore never substitutes repeated boundary frames or reads
outside a source. This is the frozen author/adapter contract. The current
App authoring boundary resolves the primary video stream's declared duration,
single-frame still semantics, or child-Sequence duration before create/range
edits. Container duration is never substituted for a missing video-stream
extent because a longer audio stream could admit nonexistent video handles. Insufficient
handles reject by default. `ShortenToAvailable` is an explicit product command,
intersects both exact source extents while retaining the edit, and commits the
shortened range in the same single Undo transaction.

Execution admission represents this authority as
`PictureSourceExtent::{Still, TimelineRange}`. A probe-proven Still is one
atemporal picture and satisfies arbitrary outgoing or incoming Transition
handle demand without a fabricated duration. A time-varying media source uses
the selected video stream's exact positive range; container duration is never a
fallback. A nested Sequence is always a timed zero-based range derived from the
same immutable child revision, even when its output pixels happen to be static.

`validate_selected_video_transition_source_handles` is the pure common
validator for Export and other immutable execution captures. It consumes one
owner Sequence, only the renderer-selected `VideoTransitionId` set, and a
`PictureSourceRef` resolver over already-captured extent facts. It revalidates
strong endpoints and exact unclamped demands, rejects missing/disabled selected
Transitions, missing or contradictory extents, and insufficient handles, and
never reads App state, the Asset Library, Project, filesystem, or FFmpeg.
File-backed Export storage must bind the extent to the same source fingerprint
and physical video-stream index as the decoder dependency before calling this
Interface; nested storage must resolve from the captured child Sequence rather
than a live Project lookup.

`PreparedVisualSchedule` compiles each exact `SequenceId + SequenceRevision`
into immutable per-Track interval indexes plus one global visible-Track activity
index. A Track's activity is the sorted, merged union of its enabled Clip and
enabled Transition half-open intervals; adjacent intervals merge, while a real
gap remains a gap. Hidden and muted Tracks contribute no activity. Each frame
first queries that global index, sorts and deduplicates the selected authored
Track indices, and only then evaluates Track opacity and the selected Tracks'
Clip/Transition indexes. Thus a thousand empty Tracks do not become a
thousand-Track frame cost, while authored stack order remains exact. Query
diagnostics report the number of Tracks actually queried and the global
activity entries inspected rather than presenting the authored Track total as
execution work. Preview and Export production Sessions own bounded Visual
Program caches whose programs query this representation at exact Timeline Time;
they do not scan every Track or Clip placement for each frame. Preparation
validates every Clip's complete placement, Clip-local, and canonical source-time
mapping state, including its derived terminal source boundary, together with all
visual Transition references and intervals before publication. This prevents a
deserialized or otherwise invalid source mapping from passing admission and
failing only in a Preview or Export worker. A failed preparation cannot enter
the cache, and a revision change cannot reuse or retain an older schedule for
the same Sequence identity.

The schedule owns placement selection only, but it snapshots enabled Clip
Effect and Mask author payloads behind shared immutable `Arc` slices. Repeated
queries therefore sample dynamic properties without cloning every Property Bag.
It applies the same rule to visual Transition definition state: definition
identity, Transition-local Property Bag, and opaque parameters form one
immutable shared snapshot, while progress and endpoint source/Clip time remain
exact per-query values. Preparation retains only the Transition identity,
range, endpoint indices, and that snapshot rather than a second mutable author
entity.
`mondrian-renderer::PreparedVisualProgram` composes that schedule with
resource-bound per-Clip Effect programs for the exact Effect-definition
registry revision plus prepared Transition readiness/blockers. This
higher-level compiler is intentionally allowed to read one immutable Sequence
revision; repeated production frame lowering receives only the validated
Prepared Visual Program. The renderer keeps raw-Sequence projection
crate-private as a scalar parity Implementation, not a callable product
Interface.
Range-level dependency queries use the same schedule's interval indexes. They
return visible ordinary Clip and Transition-endpoint occurrences with exact
Clip-local bounds, excluding hidden/muted Tracks and disabled placements
without constructing another timeline walker. Renderer preparation combines
those bounds with each Clip's temporal Effect contract before projecting nested
child windows. Export diagnostics and delivery preflight must consume this
prepared reachability; they must not reinterpret Track/Clip placement or
enumerate every frame in a long selected range.

`mondrian-renderer::PreparedVisualRangeClosure` is the sole recursive
composition of those per-Sequence range queries. It pins one exact Program set
and Effect registry revision, validates each Program's versioned conservative
visual-author fingerprint, and owns nested range projection, cycle/depth
admission, selected media, selected Transition identities, and static Basic
Title font queries. Export capture consumes this immutable closure directly.
Preview's cold-start lookahead asks the same Module whether an inclusive frame
prefix can demand file-backed picture and binary-searches the earliest such
frame; it does not scan author Tracks/Clips or special-case nested blank
leaders and Transition endpoints.

Temporal Effect input does not create another placement or source-time model.
Every lowered Clip contribution retains a `TimelineClipExecutionRef` containing
the exact Sequence identity and revision, Clip identity, signed Clip-local
sample time, and ordinary or exact Transition-side endpoint context. A temporal
request is expressed in that Clip visual Authoring Time Domain. The production
provider asks the same Prepared Visual Program to sample that execution
reference at the requested signed Clip time, and the schedule applies the
Clip's canonical time transform exactly once to obtain media source time or a
child Sequence request. A stale revision, unknown Clip, or mismatched
Transition endpoint fails closed. The provider never reads a legacy
range/speed field, holds the current decoded frame as history, or scans
`Track`/`Clip` author collections behind `RenderPlanSource`.

The effects Module prepares one exact finite time-expanded execution from the
same `PreparedEffectProgram` and `CompiledEffectGraph` that are later executed.
The schedule maps every requested Clip time back to its owning Sequence time
for exact parameter/frame-seed evaluation, separately from the canonical
Clip-to-source mapping used by media and nested Adapters. An on-grid sample
uses the ordinary Sequence frame number; an off-grid sample uses a versioned
hash of exact Sequence time and Evaluation Grid. Source retime therefore never
changes stochastic Effect identity.

`PreparedEffectTemporalExecution` freezes root graph, exact sampled graphs,
cross-time value addresses, and raw source demands as one authority. A
`PreparedTemporalFrameSet`
freezes a complete, generation-bound set of source coverage before scalar
execution and reports its exact Float32 byte total before callers materialize
it. Missing, duplicate, unexpected, stale-generation, wrongly sized, or
ambiguous coverage fails before the graph can observe a partial provider. The
admitted production graph shape is a finite Definition-stage-addressed value
projection. Negative and positive offsets become exact history/lookahead
demands; an effected upstream value reevaluates all earlier Definition stages
at that exact Clip time, including animated parameters, dynamic topology,
frame seeds, and Masks. Duplicate exact source times and graph values are
frozen once and retained to their last edge use. Stage contracts must remain
stable, cross-time edges must move to an earlier stage, and every discovered
source time/ROI must fit the declared aggregate contract. Its Effect Session executes the request
directly when the proved live set fits, or deterministically tiles and stitches
the complete output under the same source/output/tile grant. Current-time Clip
Masks execute in that graph through one frame-extent-bound prepared raster;
partial regions retain global Mask coordinates and direct/tiled results are
bit-identical. Adjustment-stack temporal input, internal same-stage temporal
branches, unbounded temporal input, stateful continuity, or unsupported
color/ROI semantics are rejected rather than rendered approximately.

Export connects this first tracer to job-local synchronous media and nested
resolution, reusing the ordinary input color/alpha preparation and nested
Program Color Context. Its provider identity conservatively includes placement,
source transform, graph, dependency, geometry, and color facts. Window and
Headless Preview use the same Timeline tracer and the same production media
Adapter: every signed source demand is submitted through the asynchronous
Preview Scheduler with CPU-working representation in its key, and only
generation-matching values already present in the Preview Frame Store may enter
the frozen set. Any missing value yields typed Temporal Pending after the
complete demand list has been visited. Preview never performs blocking decode
or substitutes its currently displayed frame as history.

`RenderPlanSource::flat_visual_items_at` projects ordinary Clips and explicit
two-input Transitions from either the crate-private direct Sequence reference
Adapter or its Prepared Visual Schedule as ordered visual items. Renderer
scalar parity tests require both Implementations to remain semantically
identical at every half-open interval edge. During the
Transition interval, one Transition replaces both endpoint placements at that
Track stack position.
Both endpoint source times remain unclamped, so Preview/Export either obtain
the requested handles or fail; neither repeats a boundary frame. Cross Dissolve
is executed by the shared Preview/Export CPU working compositor. Product
authoring uses one App-owned command seam: the default is an approximately
one-second range centered on the exact cut and snapped to the Sequence video
grid, clamped only to the endpoint placement union. Real source-handle
admission remains fail-closed and never silently selects the explicit
shortening policy. A selected Transition stores only its stable identity;
Track membership continues to derive from the strong Clip endpoints. Timeline
overlays now create Cross Dissolve at an exact adjacent unlocked video cut,
select/delete by stable identity, and resize either exact range edge through the
closed `VideoTransitionProductAction` Interface. The panel Adapter lowers its
frame-grid proposal once to an exact Sequence-local `TimelineTimeRange`; Product
dispatch carries no implicit grid, re-derives endpoint Track/lock facts, and
queries current source extents before a single Author Transaction. Create and
range admission inspect the live immutable Sequence without cloning its full
body; only the transaction constructs a candidate. Rewriting the installed
range is a typed no-op and cannot consume History. The view Adapter reports
current insufficient or unresolved source handles without modifying author
state. It obtains those observations from one immutable App-owned diagnostics
snapshot per exact author/library revision, rather than issuing one Asset
Library query per Transition on every Timeline projection. Invalid in-memory
endpoint structure remains distinct from recoverable external dependency
failure, and a snapshot spanning a library revision change is never cached.
Cross Dissolve now also lowers
to a typed working-linear GPU pass whose real readback is checked against the
shared straight-alpha scalar reference. CPU remains the scalar reference and a
valid fallback; backend choice cannot change Transition semantics. This closes
the current Cross Dissolve backend split only and does not imply generic GPU
support for every future Transition kind.

`RenderPlanSource` also projects the Sequence working color space as a required
typed value. Effect compilation consumes that value for every ordinary Clip and
Transition endpoint; it is not recovered from the Viewer, export preset,
Project default, or source-media metadata. This keeps the ownership boundary
single: the Project owns the color engine/configuration, the Sequence owns its
working space, and a Clip-local effect owns only its parameters. Any
working-space-dependent operation includes the projected identity in its
compiled graph/cache signature, so changing Sequence settings cannot reuse
pixels evaluated under the previous coefficients or processing domain.

Transform, blend mode, solid color, masks, and effects are currently exposed
through `PropertyHost`/`PropertyBag`; the source-time map is a separate exact
domain transform rather than parameter automation. Every product definition carries
a versioned `ParameterSchema` with an address-independent `ParameterId`, value
type, definition default, automation capability, typed unit,
numeric/enum/resource, Hold/Linear/Bezier execution semantics, message, and
cache-impact contracts. Effect execution resolves the stable ID exactly; the
instance-qualified string path remains only an authoring/UI address alias and
cannot define execution identity. `PropertyBag::validate` rejects malformed
persisted descriptors, values, channel layouts, keyframe order, enum indices,
and interpolation before the project enters execution. Visual and audio
automation share exact curve primitives, stable Parameter IDs, and the same
Parameter Schema language. Audio Processor instances capture a schema snapshot
beside the exact curve so missing plugins remain editable; a known built-in must
still match its canonical definition schema exactly before compilation. Numeric
audio schemas may use exact integer sample-frame units or sample-rate-independent
milliseconds; values must remain exactly representable in the shared curve
domain. The built-in Lookahead Limiter therefore persists Lookahead in
milliseconds but marks it non-animatable and topology-affecting; audio plan
preparation rounds it upward once to the concrete sample grid. A parameter that
changes storage, latency, or continuity topology forces plan re-preparation
rather than a live callback event.
Inserted CLAP and VST3 processor definitions store the selected binary's SHA-256
revision; an all-zero revision is invalid. Processor parameters may also carry
bounded plugin display metadata:
the native default name and hidden-control flag. The `ui` snapshot is required
in the alpha Project format; built-ins use an empty display name and visible
control. The display snapshot
does not alter `ParameterSchema`, automation identity, saved opaque state, or
binary revision binding; malformed control text is rejected during validation.
An explicit CLAP or VST3 rebind Rack edit
compares the old definition before replacing only that revision. It rejects a
different plugin ID, schema version, or stale instance and commits only after
complete Audio Program validation. The installed path remains machine-local.
An explicitly unbound definition (`binary_sha256: null`) stays editable but
fails native preparation until explicitly rebound. The alpha format requires
this field in every plugin definition: one required nullable decoder rejects
omission while retaining explicit null. Processor definition objects reject
unknown fields for built-in, CLAP and VST3 variants; loading cannot silently
strip unsupported author intent. Canonical pinned and explicit-unbound payloads
round-trip without migrations or aliases. VST3 discovery, insertion, explicit
rebind and isolated native preparation are implemented by the application/audio
adapters under the same author contract; the broader native bus/event/platform
qualification remains separate from this persisted definition admission.

Automation authoring uses `AnimationParameterAddress { animation_track_id,
parameter_id }` as the stable property-instance address and `KeyframeId` as the
stable control-point identity. A `PropertyBag` resolves that pair to its current
path only at the mutation boundary. Selection, clipboard, and UI commands never
persist point indices, key times, display labels, or paths as identity; repeated
effects with the same `ParameterId` therefore remain distinct, while a
definition-compatible path alias change does not invalidate selection.

Moving a key is the atomic `EditKeyframe` mutation. It validates the complete
multi-channel key, target-time collision, value schema, and final curve before
publication, while preserving the key ID, interpolation handles, and temporal
flags. Stale or ambiguous identities and collisions reject the detached
candidate without advancing Author Generation, Sequence Author Revision,
dirty state, or Undo history. Insert, move/value edit, and remove are
incremental intents; no editor may implement one gesture by replacing the
whole curve or by exposing a remove-then-insert intermediate.

`ExactAutomationCurve::prepared_segments` validates author order, finite values,
and Bezier time monotonicity once, then returns immutable interpolation segments
whose evaluator reuses the same Hold/Linear/Bezier mathematics as direct curve
evaluation. Execution Modules may lower those segments onto their Evaluation
Grid and advance span cursors; they may not copy the interpolation formulas or
reinterpret the persisted author curve.
Direct key upserts validate a detached curve before publication as well. A
rejected key with an invalid Bezier time span or duplicate `KeyframeId` leaves
the prior curve and its evaluation unchanged.
Exact audio automation also stores a per-key tangent constraint independent of
the execution segment kind. The stable-ID `SetInterpolation` author edit maps
hold, linear, manual Bezier, auto Bezier, and continuous Bezier to canonical
exact handles. Neighbor changes regenerate constrained handles on a detached
curve. The current alpha codec requires explicit tangent-mode data; missing
mode fields reject instead of inferring an older manual format. Complete-selection
`SetInterpolations` validates all unique stable IDs and the definition family,
applies all constraints, then normalizes once before atomic publication. Stale
IDs and schema-disallowed interpolation families reject before Sequence
publication.

Mask scalar properties are part of the persisted Property Bag, not runtime
defaults. Every complete shape key owns a stable `KeyframeId`, exact Clip-local
`TimelineTime`, geometry, and an explicit Hold/Linear outgoing interpolation.
Project validation requires the canonical feather, opacity, expansion, invert,
and operation Parameter IDs; unique key identities; strict time order; finite,
bounded geometry; and topology-compatible endpoints for Linear interpolation.
Static Masks contain exactly one canonical time-zero Hold key. Enabling shape
animation does not synthesize a duplicate key; disabling it collapses the
evaluated shape atomically while retaining an exact-time key identity when one
exists. Failed geometry or topology writes leave the detached candidate
unchanged. Copy, split, fragment, precompose, and Sequence duplication fork all
Mask and shape-key identities. Saving and reopening must preserve those exact
identities and evaluated semantics rather than reconstructing defaults.

`Clip` is the deep Mask authoring Interface. Add, enable, lock, remove, stable
relative reorder, parameter preparation/application, shape-animation changes,
and complete shape writes do not expose vector indexes or parse UUIDs from
property strings. A locked Mask still permits execution enable/disable and
unlocking, but rejects parameter, geometry, order, and removal edits.

Completed motion analysis enters this same Interface through
`Clip::apply_mask_tracking_result`. Timeline rechecks Track/Mask lock, validates
the complete recipe and ordered generated range on a detached candidate, then
atomically replaces that range. An existing exact-time shape key retains its
`KeyframeId`; failure leaves every key and the prior recipe untouched. Manual
shape writes or disabling shape animation clear tracking provenance. Clip copy,
split and fragmentation fork `TrackingId` together with Mask and generated-key
identities so two author objects never share one analysis lineage.

Every structural Timeline command ends by compacting the three dependent
author graphs as one invariant-restoration step: Clip link groups, visual
Transition strong references, and the Sequence audio program. The resulting
candidate is then fully validated and atomically committed by
`AuthoringSession`.

## Render Projection

Timeline internals are projected into `FlatVisualItem` through
`RenderPlanSource`. The renderer's frame-lowering Implementation consumes that
Interface and never traverses `Sequence`, `Track`, or `Clip`. Direct Sequence
projection is a crate-private scalar semantic reference. A separate renderer-owned
compiler accepts one immutable Sequence revision and publishes a
`PreparedVisualProgram` containing the Prepared Visual Schedule plus per-Clip
prepared Effect programs. The renderer then builds a transient
`PreparedVisualFrameClosure`, which is the sole owner of recursive visual
semantics: nested source-time mapping, cycle/depth admission, child canvas and
color context, Transition and temporal bindings, and placement-instance paths.
It resolves and fingerprint-validates one exact `Arc<PreparedVisualProgram>`
per Sequence before any frame callback; that callback receives no raw Sequence.
Preview and Export consume that closure. Their Modules retain media adaptation,
pixel materialization/compositing, and consumer-specific scheduling, but may
only resolve the closure's typed child bindings; they cannot own another nested
Timeline walker or reinterpret recursion.

`PreparedVisualSchedule::source_identity(...)` is the sole range-level author
proof used by Smart Render. Behind that small Interface it checks the complete
half-open interval against visible/unmuted Track activity, enabled Clip and
Transition intervals, effective Blend state, static Track/Clip Opacity and
Transform, source-time scale, placement interpretation, and enabled
Effect/Mask state. It returns only one Asset plus one exact 1x source range.
Gaps, overlaps, generated/nested content, Transition endpoints, animation,
retime, or processing produce no candidate. Export therefore consumes a deep
prepared-Timeline fact instead of rescanning Tracks and Clips or maintaining a
second list of passthrough rules.

## Dynamic HDR Program Module

`Sequence::dynamic_hdr` is the only authoring authority for final-Program
dynamic metadata. It is independent of `SequenceSettings`, Tracks, and Clips:
metadata describes the composited Program Output after group/clip/timeline
grading, transitions, nesting, and effects. The closed author state contains an
explicit delivery intent plus at most 8 analyzed Programs, each with at most
4,096 exact frame-grid-aligned, contiguous shots. ST 2094-40 Application #4 and
Dolby Vision use distinct payload models; a generic key/value metadata bag is
not accepted.

Each Program binds Adapter identity/version/schema, the complete Prepared
Visual author fingerprint analyzed, and the canonical metadata SHA-256. Any
picture edit makes projection stale. `Remake` is a strong Program reference;
removing its target fails atomically. Range projection intersects and rebases
exact half-open shot ranges, and Sequence duplication rekeys Program and Shot
IDs while retaining analysis provenance. Product edits enter the normal
Authoring Session, validate the detached complete state, advance one revision,
and produce one Undo receipt. Machine-local executable paths, licenses, adopter
status, and entitlement secrets are never persisted in Timeline author state.

Direct Asset placement treats a coherent still-image picture as timeless: it
requires an admitted primary picture and valid geometry, not nonzero probed
media duration. The existing Timeline still-clip duration remains authoritative.
Timed Video and Audio Assets continue to require a positive media duration.


### Bounded numeric integer animation

Integer representation does not require categorical animation. Generic Int
schemas default to Hold, while an owner may explicitly admit Linear/Bezier when
it supplies a numeric hard range entirely inside the exact f64 integer domain
[-2^53, 2^53]. Wider or unbounded interpolated Int schemas fail validation before
channel lowering. Bool/Enum and other categorical representations retain their
Hold-only contract. Canonical numeric channels evaluate the curve and round
integer samples to the nearest integer, with halfway values away from zero.
OpenFX Integer controls use this same path with stricter signed 32-bit hard
bounds and a one-unit editor step; no plugin-specific curve evaluator exists.


### Definition-owned new-key interpolation

`ParameterSchema::allowed_interpolations` is ordered: its first entry is the
new-key default. Generic numeric definitions put Linear first; categorical and
generic Int definitions use Hold. Plugin definitions put their declared default
first while retaining other admitted user choices. Animation enable, value writes
that insert keys, and App curve insertion all ask the same core
`AnimatedProperty::default_interpolation` seam. Numeric Int writes no longer
normalize explicit owner-admitted modes to Hold; their bounded schema governs
admission. Existing keys retain their authored handles and temporal flags.

Enum parameter choices retain Core's explicit declared caption alongside the
stable key and localization address. Clip blend options use their canonical
display declarations while persisted values and discrete automation remain the
existing stable keys. Caption equality never merges distinct author choices.

Clip blend choice message addresses are the registered `blend-mode-*` messages,
shared with the specialized menu rather than a second unresolved address set.
Generic Inspector choices therefore use the same English/Chinese/pseudo catalog.

### Processor channel admission

Scalar audio automation and exact integer processor values consume channel zero
of their validated canonical schema. Core enforces complete contract cardinality
and atomic normalization for every full or sparse property write.

Audio curve inspection supplies an immutable `AudioAutomationCurveContract`
resolved from the target definition. Its `preview_edit` admits parameter identity,
scalar keys and absolute handle values, animation permission and interpolation
families through the same numeric schema validator used by canonical audio
state. Component pan curves admit both keys and controls within [-1, 1]; gain
curves retain their declared decibel bounds. Processor curves retain the complete
saved parameter schema, including integer and non-animatable contracts.

Both UI projection and fresh author admission prepare through this contract.
The author path publishes the prepared curve into a structurally shared Sequence
candidate, validates the complete Audio Program, and only then commits. A preview
never publishes a transaction, generation, or history entry. The UI samples Core
prepared segments once per edit and returns the admitted action and geometry
from that same candidate. Constrained handle normalization cannot leave an
illegal preview when a key crosses a neighbor; owner time and stable key identity
remain authoritative.

### Numeric automation ownership

Timeline reexports only Core's `Keyframe` value DTO and `InterpolationType`.
The unused generic `KeyframeTrack`/`Interpolatable` API is removed from both
crates. Author numeric curves remain Core property channels and exact curves;
Timeline does not provide a competing curve evaluator or mutation authority.


### Atomic audio key-set time edits

`AudioAutomationEdit::ShiftKeyframes` names one unique complete stable key set
and an exact signed owner-time delta. The Timeline delegates final-topology
admission to ExactAutomationCurve, preserves scalar values and tangent mode, and
uses the same lock, numeric-contract and author generation rules as other audio
edits. A Processing Scope curve remains Scope-owned even when the Inspector
projects a chosen Clip occurrence; its canonical author bounds are not replaced
by that Clip's visible viewport.


Selected audio key values use one definition-bounded common increment in the
stable-address automation editor. The candidate shares preview and canonical
admission, retaining exact times, IDs, and unaffected curves. Audio-specific
control-value limits and shared owner locks are checked before sequence
publication; no sequential per-key transaction is used.


Audio batch interpolation is one AudioAutomationEditRequest, with definition-backed complete-selection preparation. Constraint-created controls must fit current hard bounds; refusal preserves the whole Sequence, and later legal edits remain usable.

### Exact audio automation group paste

AudioAutomationEdit::PasteKeyframes lowers one complete exact group through Core's
batch paste primitive. AudioAutomationCurveContract uses the same definition
admission for preview and author publication. The existing target resolution,
owner locks, full AudioProgram validation and no-op outcome remain the sole
Timeline authoring path. App clipboard payloads never bypass this edit interface.

AudioAutomationEdit::TransformKeyframes combines exact time translation with one
numeric-contract value displacement for a complete stable key set. The existing
Timeline curve editor delegates atomic final-topology preparation to Core and
validates the resulting author state before publication. Preview and execution
consume the same definition-admitted edit; the UI does not own another evaluator.

### Definition reset for audio author parameters

AudioAutomationEdit::ResetToDefault uses the resolved definition schema,
independent of playhead or sampled curve value. Timeline's shared
default_numeric_automation prepares and validates the unkeyed definition curve;
AudioProcessorRackEdit::ResetParameterToDefault reuses it for both animatable
and static integer processor parameters. Existing target/rack locks, schema
validation, no-op outcomes and sequence publication apply. Optional automation
returns to its static field; processor curves retain parameter and instance
identity. App author transactions provide one Undo and durable snapshot history.


### Complete audio routing candidate admission

Timeline builds one retained author graph for both final cycle validation and
bulk menu admission. Main routes and processor sidechains include disabled
edges. Processor targets cover pre/post racks on Tracks, Buses and Outputs,
and every Track materializing a shared processing Scope. The builder indexes
Scope bindings and processor ownership once, rather than rescanning all racks
for each sidechain or cloning Sequences for menu options.

`inspect_audio_route_candidates` validates retained endpoint addresses and
projects source Track locks. Its principal and processor addition queries use
complete graph reachability; self-edges and feedback through any combination
of retained routes are unavailable. Unused Scopes retain processor identity
without inventing a signal occurrence. Native bus keys/layouts remain processor
preparation facts, and complete author transactions remain the final authority.
Inspection and refused edits never publish state or history.

### Retained processor sidechain inspection

`inspect_audio_processor_sidechain` resolves a canonical route and its source-lock
admission without querying native bus availability. Product route controls and
actual mutations share this inspection; disabled routes and unavailable plugin
ports retain their author identity and remain removable under the same lock rule.

### Native processor author transactions

SetNativeAuthorState is one closed, targeted Rack operation. The existing Rack
query owns address, shared-Scope lock and Processor resolution. Pinned native
definition and each written ParameterSchema must match exactly; duplicate IDs,
invalid scalar values and an unchosen keyed write are explicitly refused.
A qualified exact owner-time policy preserves and edits the existing curve.
Parameters and optional opaque bytes publish together after complete candidate
Audio Program validation. None preserves opaque state; Some(empty) is an explicit
replacement. Neighboring processors, bypass, routes and unwritten curves remain
current. Opaque data remains structurally shared; Timeline cannot interpret its
format, prove native callback origin, or install execution state.

### Native parameter automation author policy

Native audio author values carry a closed `NativeAudioParameterWriteMode`:
`Unkeyed` refuses any existing keys; `AtOwnerTime(DomainTime)` writes at an
explicit exact Sequence or Processing Scope time. The resolved automation
inspection checks that domain. `AudioAutomationCurveContract::preview_value_at_time`
retains an existing key identity/interpolation/tangent intent, or creates a key
using the definition's first admitted interpolation, then uses the ordinary
complete curve edit and normalization. A private prepared batch prevents partial
parameter/state publication; the complete Audio Program still validates before
the candidate Sequence is published. No native normalized coordinate, sample
cursor or UI frame is a substitute author time. The product must prove actual
installed origin separately and hand accepted values to the same-live canonical
audio Plan before acknowledging their retained native delivery.

### Native host parameter reference removal

`AudioProcessorParameter::automation` is an explicit optional host reference.
`Some` owns the existing exact curve and unkeyed host value. `None` keeps the
stable `ParameterId`, complete schema and display facts, but has no host value
or keyframes. The definition default remains metadata. Native opaque state and
current native observations own the plugin value; clearing a reference does not
reset it. Built-ins require a present host curve.

`NativeAudioParameterOperation` preserves the source order of Values and
ClearAutomation operations, including repeated IDs. Timeline prepares the whole
ordered batch before the existing Session publishes it. Clear removes the entire
curve, including an unkeyed value. Clearing an already removed ID is a no-op, not
a new parameter. A later admitted Value explicitly binds a new host curve. An
invalid suffix refuses all preceding operations and opaque-state changes.
Explicit key authoring still uses the sole exact owner-domain curve contract.


### Native parameter execution time

Native Process parameter callbacks use audio_automation_execution_time over the
same exact owner/domain projection as UI audio automation. Execution refuses
outside a selected occurrence's half-open extent; it never clamps a callback to
an endpoint or fabricates a boundary key. Inspector playhead projection retains
its existing explicit clamping policy. An absent native automation reference
keeps stable schema metadata; a real Value may create its canonical reference,
while Clear and RESCAN_VALUES never substitute schema.default as native current.


### Native audio gesture finality

`AuthoringSession::finish_native_audio_gesture` receives the explicit native
completion kind in addition to the targeted update. Nonterminal observations do
not seal history. Coherent configuration requires actual opaque bytes. Parameter
completion requires both the current authored processor and completion to have
no opaque state; it cannot persist scalar edits beside a stale private seed.
Both paths use the same pending group, one Undo entry and normal archive snapshot.
The product supplies finality only after the retained callback prefix, canonical
parameter Plan and exact same-object acknowledgement have been accepted.
