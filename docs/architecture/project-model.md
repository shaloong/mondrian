# Project Model

Mondrian uses a lightweight project document. The project file
stores editing decisions, project settings, sequence structure, and asset-library
metadata. Rebuildable caches, proxies, waveforms, thumbnails, and preview renders
must live outside `.mdp`.

## Portable project package

The `.mdp` writer includes only `manifest.json`, `project.json`, and
`library/index.db`; external media and LUT files remain external to an ordinary
save. Explicit `.mdpkg` export captures one Project and Library snapshot,
deduplicates canonical dependency paths, copies each local file to a bounded
relative entry, and records exact source spellings, length, and SHA-256 in a
versioned manifest. The directory is published atomically with create-only
semantics. Missing resources and unsupported transitive Custom OCIO dependencies
fail preflight rather than producing a partial package.

Package open verifies every file and the nested `.mdp` before Session handoff,
then remaps typed LUT/resource references and SQLite file Assets in a private
Library generation. Asset IDs and valid media/audio probe bindings survive
rebinding to byte-identical files. The imported Session is unsaved; its first
ordinary `.mdp` save targets a new sibling and never rewrites the package.

The File menu exposes a destination dialog, background copy progress, and
cancel. Ordinary `.mdp` Save/Save As keeps external file references; explicit
`.mdpkg` export always embeds admitted local dependencies. A linked option
inside the package command would duplicate ordinary save and make a
supposedly portable artifact depend on its source machine, so the two file
actions provide the choice directly. The relocated-package test removes the
original LUT and proves identical Viewer and Export pixels after reopening;
the real-media relocated-package test deletes the source video, proves bundled
Preview decode pixel parity, admits an Export snapshot bound to the bundled
file with its exact video stream and fingerprint, and encodes a valid single
PNG frame from that file. A physical second-machine run remains release
qualification.
Installed third-party plugin binaries and fonts must not be bundled without a
distributable license. Generated caches remain excluded.
CLAP processor definitions in `project.json` retain the selected binary's
SHA-256 revision, but never the installed machine path or the binary itself.
Preview and Export reject a different revision until the author explicitly
rebinds that processor; copying the project does not silently substitute sound.

Persistent Timeline render-cache artifacts live in a versioned machine-local
cache namespace. Project/Sequence authoring persists only enablement and format
intent; no artifact path, LRU state, checksum, cache hit, or rendered pixel is
Project state. See [Timeline Render Cache](timeline-render-cache.md).

## Persistent Project Document

`mondrian-project::ProjectDocument` is the canonical saved project payload inside
`.mdp`:

- `schema_version`
- `project_id`
- `document_revision`
- `meta: ProjectMeta`
- `settings: ProjectSettings`
- `color_environment: ProjectColorEnvironment`
- `new_sequence_defaults: SequenceSettings`
- `sequences: SequenceCollection`
- `gallery: ProjectGallery`
- `proxy_mode_assets: AuthoringSet<AssetId>` (persisted with the exact
  canonical `BTreeSet<AssetId>` JSON representation)

`mondrian-core` keeps only shared project metadata and settings types. It does
not define a second top-level project container.

Camera RAW controls are asset-library author state, not Project/Sequence/Clip
duplicates. `AssetMediaInterpretation.camera_raw` stores exact fixed-point
exposure, camera-versus-authored white balance, and debayer quality. Probe facts
such as CFA, bit depth, camera model, ColorMatrix, and AsShotNeutral remain in
the media snapshot. The immutable Export dependency freezes both sets, while
the versioned runtime development intent combines them at the Media boundary.
One Asset `SetInterpretation` action replaces the complete interpretation
atomically; dialog draft changes do not write SQLite.

`document_revision` advances only after an explicit project save succeeds. It
is persistence/conflict evidence, not author-semantic identity. Each persisted
Sequence owns an independent monotonic `SequenceRevision`; Playback, Preview,
audio compilation, and render caches bind that revision, so an edited draft or
failed save cannot continue under an older Timeline identity.

`ProjectColorEnvironment` privately owns the one persisted product-mode selector
for Mondrian Standard, ACES, or Custom OCIO and exposes that exact value through
its stable interface. Callers cannot construct or mutate a partial environment
by reaching through a public field. This keeps the top-level Project seam
available for future environment-wide invariants without changing its JSON
shape. A Sequence never stores, overrides, or inherits another engine.
`SequenceColorSettings` stores only the working domain, media-input policy, and
Program Output policy interpreted inside the Project environment.
`SequenceDeliveryDefaults` separately stores encoded range/bit-depth defaults
and authored HDR metadata.

`ProjectSettings` remains a container/runtime policy object (proxy, cache and
autosave settings); placing the engine there would mix image semantics with
runtime preferences. `new_sequence_defaults` is a complete Sequence template.
Project creation owns both the environment and this template, and the first
Sequence receives an exact copy. Updating the template affects only future
Sequences. It is not consulted by playback, validation, export, or an existing
Sequence.

Document validation checks the template and every existing Sequence against
the exact Project engine. Mondrian Standard pins Linear Rec.2020; Custom OCIO
pins the working and output routes covered by its saved processor identity;
ACES permits its supported explicit working spaces. An incompatible candidate
cannot enter a saved document or author transaction.
Execution does not persist a second resolved color bag. It derives a closed
`ProgramColorContext` from the validated `ProjectColorEnvironment` and exact
Sequence settings. That context has private fields and a closed encoded-or-
working output, so deserialization, restore, Preview, and Export cannot bypass
Project validation by assembling an engine/working/output/intent combination.
Root construction repeats the necessary engine-qualified checks at the
execution boundary; nested construction consumes that proven parent context.
`Sequence::validate_author_contract` is the sole local Sequence-body seam for
revision, settings/color, author identities, Audio Program, Track/Clip time,
Basic Title, Transform, Effect, and Mask validation. `ProjectDocument` adds
collection-wide nesting/reference validation around it. Selected-range Export
admission reuses the local seam only for its exact captured root/nested closure;
it neither requires unrelated Project Sequences nor duplicates these rules in
an execution crate.

Effect author state persists only the Core-owned stable type identity,
definition-stable parameter schemas, instance addresses, static values, and
exact animation curves. Executable grade math is deliberately absent from the
document. In particular, `builtin.color_wheel` remains the persisted Primaries
compatibility key and `builtin.asc_cdl` Vec3 keyframes round-trip through
`project.json` inside the `.mdp` archive without label- or index-based identity
translation. `builtin.curves` persists each non-animatable curve as a validated
ordered `PropertyValue::Curve`; `.mdp` round-trip preserves every control point,
the effect identity, the instance `AnimationTrackId`, and the definition
`ParameterId`. The derived 256-sample CPU/GPU resource is never serialized.
`builtin.qualifier` follows the same split: its non-animatable
`PropertyValue::QualifierSamples` persists one to sixteen finite normalized RGB
samples with explicit Include/Exclude operations and at least one Include.
Archive save/reopen preserves sample order and values, EffectId,
AnimationTrackId, and ParameterId, then revalidates the reopened author state.
`PreparedQualifier`, normalized execution coordinates, fingerprints, matte
planes, and GPU pass resources are derived runtime state and never enter
`project.json`.

Gamut Compression persists only `builtin.gamut_compression` plus its stable
`amount` Parameter Schema and authored automation. Highlight Recovery persists
only `builtin.highlight_recovery` plus `threshold`, `rolloff`, and `strength`.
Archive save/reopen preserves EffectId, instance AnimationTrackId,
definition-stable ParameterId, and values; working/AP1 matrices, luminance
coefficients, compiled grades, GPU uniforms, and shader programs are rebuilt
from the validated Sequence working-space context.

HDR Grading persists only `builtin.hdr_grading`, its 33 stable Parameter
Schemas, typed property values, and automation. Archive save/reopen preserves
EffectId, owner-local AnimationTrackId, definition-stable ParameterId, values,
and the definition-owned Global/six-zone Inspector groups. Zone sample tables,
working-space luminance coefficients, semantic fingerprints, GPU atlas slots,
and uniforms are derived execution state and never enter `project.json`.

Grade hierarchy author state follows the same author/execution split. A
Sequence persists its Grade Definition catalog, named Versions, active Version
references, bounded Core `GradeGraph` DAGs, Grade Groups, Clip assignments, and
one optional Timeline Grade assignment. Shared Grade is represented only by
repeated typed references to one Definition. Version creation forks graph,
Effect, and automation identities once; active-Version switching does not copy
the graph. Archive validation rejects missing references, duplicate identities,
invalid topology, empty names, and configured size/fan-in/version-limit
violations.

The Project Gallery is deliberate authored reference media rather than a
rebuildable cache. Each of at most 512 stills stores a non-empty name, strong
source Sequence and active Grade Version bindings, exact source time, a
presentation-contract fingerprint, bounded working-linear statistics, and one
canonical RGBA8 sRGB PNG of at most 64 MiB compressed and 256 MiB decoded. JSON carries the PNG as base64 so the
existing canonical three-entry `.mdp` layout stays portable and requires no
parallel archive-entry namespace.

Project validation closes every Sequence/Grade Version reference, decodes each
PNG under strict 16K-per-axis and 256 MiB allocation limits, requires canonical
RGBA8 pixels, and requires its real dimensions to match the declared non-zero extent.
Corrupt, truncated, oversized, or misdeclared stills fail project admission.
The frozen binding records which Grade Versions produced the reference; it
does not follow later active-Version changes. Shot Match evidence embeds the
reference statistics it consumed, so removing an otherwise unreferenced still
does not make an already-authored Grade Version invalid.

Prepared Grade resources, compiled schedules, stage bindings, cache signatures,
GPU resources, and retained-byte estimates are runtime evidence and are never
serialized. `AuthoringFootprint` traverses Grade catalogs, graphs, Effects, and
automation through their structurally shared collections, so bounded History
charges shared roots once while conservatively accounting detached Version
branches.

Custom OCIO dynamic properties remain part of the persisted global
`ProjectColorEnvironment`, not Sequence or monitor preference state. Their
legacy-compatible `property`/`value` representation is accepted only after
strict typed canonicalization, unique-kind ordering, complete OCIO component
counts, and curve validation. Static processor identity is a derived runtime
projection that removes the changing payload; it is never persisted in place
of the complete author identity.

Clip Mask author state follows the same persistence boundary. `.mdp`
save/reopen retains the ordered masks, stable `MaskId`, shape-animation
`KeyframeId`, exact `TimelineTime`, Rectangle/Ellipse geometry, every Bezier
position and incoming/outgoing control, scalar parameters, and operation. It
revalidates those identities and values on reopen. Prepared mask rasters,
flattened paths/spatial indices, `AlphaMask` planes, combined mattes, compiled
graph nodes, and GPU textures are execution state and are never serialized.
An optional `MaskTrackingRecipe` additionally persists stable `TrackingId`,
motion model/direction, exact anchor and generated range, bounded settings,
complete admitted source fingerprint, physical video-stream index, and summary
quality evidence. The generated shapes are the authoritative ordinary shape
keys. Decoded frames, features, image pyramids, cancellation state and result
cache are Session/runtime resources and never enter `project.json`.

`ProjectDocument::prepare_authoring_validation_certificate` is the full
validation Interface and `ProjectDocument::validate` invokes it and discards
the result. Its opaque, process-local
`ProjectAuthoringValidationCertificate` combines exact per-Sequence author
certificates with the sole strongly anchored Sequence dependency certificate.
It is neither serialized nor cloneable, has no author-state getter, and never
enters persistence, History, or execution snapshots. Incremental preparation
still calls the one cheap `validate_document_contract` Implementation before
reusing evidence; only Project identity and the exact color environment are
separately bound because they define certificate continuity.

Replacing the Project color environment is one atomic Project action carrying
a complete `ProjectColorEnvironment`. `AppState` first prepares the exact OCIO
dependency, then validates the template and every Sequence. Only if all checks
pass does it commit one Project snapshot, stop playback and rotate preview
execution. It never rewrites Sequence settings or silently substitutes another
engine/output route. A failure leaves the previous environment and history
unchanged.

The Project Settings draft edits this same global environment. A Custom OCIO
selection collects the future-Sequence template and every current Sequence,
deduplicates all required Program Output targets, and pins them together into
one complete config/resource/processor identity before it can replace the
draft. Every target must resolve to one unambiguous display/View binding; one
missing or ambiguous target rejects the whole candidate rather than retaining a
partially usable project engine. The current Custom identity intentionally pins
one exact working space, so a Project using several Sequence working spaces
must unify them before selecting Custom OCIO. The final AppState transaction
still revalidates the template and every Sequence, so a stale UI snapshot
cannot commit an incomplete identity. If an already-authored Custom dependency
is unavailable on reopen, the document preserves the exact author intent;
execution prepare fails closed until the dependency is restored. It must not
fall back to Mondrian Standard, ACES, or a same-path-but-different config.

Nested color integration is not a Sequence-global setting. It belongs to each
`ClipContent::NestedSequence` placement edge, because the same child can be
placed by different parents with different handoff intent. All such edges
remain inside the one Project engine. The edge either composites in the child
working space and converts once to the parent, or evaluates the child directly
in the parent working space. A future baked-output mode cannot be exposed until
its output/input identities, stateful effects, Alpha semantics and
preview/export reference corpus are complete.

## Runtime State

`AuthoringSession` owns the complete mutable authoring aggregate:

- canonical `ProjectDocument` and Sequence collection;
- Project file/runtime paths and the asset-library authority;
- active/default Sequence navigation;
- project-wide bounded history;
- `AuthoringSessionId`, `AuthorGeneration`, and manual/autosave baselines.

`AppState` composes that Session with runtime-only product state:

- one `Arc<ProjectRuntimeLease>` holding logical-Project,
  publication-target, and runtime kernel authority;
- selection state
- playback/audio state
- render queue/export draft
- clipboard and animation selections
- UI-facing status log

Machine-local Project runtime authority is keyed by the complete
domain-separated identity of the normalized publication target plus
`ProjectId`; neither a path nor its digest alone is mutation authority. The
payload lives under stable per-user state rather than process-temporary storage
and is admitted only after the current schema-v3 owner manifest durably binds
both members of that allocation identity. Save As keeps that owner allocation
stable; the Recovery Manifest alone owns canonical-path rebinding and recovery
points.

`ProjectRuntimeLease` composes independent kernel-backed exclusions for the
logical Project ID, every admitted publication target, and the exact runtime
root. File presence, PID text, or a path-only lookup grants no authority.
Namespace identity is revalidated before mutation, and every owner mismatch or
indeterminate publication fails closed. The active Session, persistence worker,
and recovery publisher share the exact lease; completions carry only scalar
identity. Platform path spelling, lock mechanics, and cleanup rules are defined
in [Persistence and Recovery](persistence-and-recovery.md).
Retired generation records may hold additional old-Project lease Arcs until
their `Weak<AssetLibrary>` evidence reaches zero. A second App process fails
before mutation whether it targets an alias, a copied archive
with the same Project identity, or the same owner-valid runtime tree. This lease
does not prove the current Authoring Session or Asset Library generation;
in-process work validates those semantic identities separately.

Recovery discovery returns complete immutable candidate evidence rather than a
path pair: Project ID, paired runtime root, canonical/autosave paths,
author/Library/document revisions, timestamp, and archive hash. Candidate
ordering is deterministic. A same-Project canonical archive suppresses only an
older document revision; equal revisions and missing canonical archives remain
recoverable. Selection and post-lease admission both match the exact evidence.
Crash cleanup is lease-scoped and conservative: it removes abandoned direct
staging leaves and manifest-unreferenced autosaves only under that exact root;
a missing/invalid manifest, unknown entry, directory, link, or sibling root is
preserved.

Stable runtime children are established only through that leased owner Module.
In particular, first autosave durably creates or validates the direct
`autosave/` directory before a worker creates either its SQLite snapshot or
archive; unconfirmed/indeterminate publication admits no archive, and a file or
symbolic link at that location fails closed. Every autosave leaf includes
the captured wall-clock millisecond, Author Generation, and a fresh random UUID,
and the archive remains `CreateNew` through its final namespace operation. The
name is diagnostic uniqueness, not authority: a collision fails closed without
changing an existing archive, and a published autosave is immutable. Archive
open extracts into a new immutable, explicitly ephemeral
`library-generation-<uuid>/` and opens SQLite only after extraction and schema
checks complete. This regenerable generation has no recovery-directory
durability obligation. Project replacement
first pauses the old Persistence Generation and waits for its FIFO barrier.
Candidate failure drops the uninstalled generation and resumes only the exact
pause token; success retires that token, records the prior library through weak
lifetime evidence, and installs the already-validated Session binding. No live
SQLite directory is renamed, swapped, or replaced.

Creating a new Project has an additional first-publication boundary. Its
destination carries create-only/no-overwrite intent through archive preparation
to the final kernel namespace operation; a preflight `exists()` observation is
never the mutation authority. The candidate Session, Library generation,
runtime Lease, and manual destination remain uninstalled until the exact initial
manual publication succeeds, the Completion matches the candidate Session,
Persistence Generation, Lease,
author generation, Asset Library revision, request, and destination, and
`AuthoringSession::mark_saved` accepts the resulting durable baseline. Only
then may the old handoff token be retired and the candidate become App
authority, with its manual destination replaced by a `ReplaceExisting` binding
for every later Save. Submission, publication, Completion-evidence, baseline,
or handoff failure retires the uninstalled candidate and resumes only the prior
exact handoff token. A file that was durably published before a later lifecycle
failure is merely an ordinary external artifact; it cannot install App state.

Publication preparation claims its bounded opaque sibling with direct
`create_new`/no-follow semantics rather than truncating an existing pathname.
The retained writer object remains the verification source: the archive Module
reads every exact entry through EOF to prove length and ZIP CRC, then streams
the whole file through the same filesystem object to compute its exact length
and SHA-256. It neither reopens the temporary pathname nor reparses the Project.
Immediately before the platform atomic primitive, the Module requires
`symlink_metadata` to report a direct regular file and proves the named
filesystem object still matches the retained handle identity. RAII cleanup
repeats that proof and preserves any already-observed replacement instead of
deleting it as if it were owned. The source handle remains open through the
single [Storage Publication](storage-publication.md) operation. Replacement is
pathname-based: the Project Runtime/publication Lease coordinates Mondrian
publishers, while Storage verifies source/target identities and classifies the
observed postcondition. Neither layer claims a portable compare-and-swap against
an uncooperative third-party writer.

After and only after durable publication, the archive Module returns one
private-construction, non-`Clone`, by-value
`ProjectArchivePublicationEvidence`. It binds the exact publication mode and
path to the embedded Project identity/document revision and observed whole-file
length/SHA-256. Recovery Manifest publication that admits a new recovery point
consumes that value, rejects any mode other than `CreateNew`, and derives its
path, Project ID, document revision, and hash only from the evidence. Production
therefore does not reopen or deserialize a just-created autosave between archive
and Manifest publication. The evidence proves one construction event; it is not
continuing path authority.

A matching persistence Completion may advance publication evidence but cannot
author Project metadata. `AuthoringSession::mark_saved` requires exact Author
Generation and Asset Library revision, verifies that every authored
`ProjectMeta` field equals the current snapshot, and accepts only the
publication-owned `updated_at`. Forged metadata therefore rejects the whole
baseline update atomically.

Recovery admission opens manifest, source, canonical Project, and staging
leaves as direct regular files. It hashes, validates, copies, and finally loads
through retained file objects, so a verified staging pathname is never reopened
after another filesystem actor could replace it. Discovery, selection, and
recovery all rehash and reparse the current archive object despite the original
publication evidence. A proven pre-namespace Manifest failure leaves the old
Manifest and all archives it references intact. A durability-unconfirmed or
namespace-indeterminate result suppresses archive cleanup because the current
Manifest authority is not proven. A new unreferenced create-only archive may
remain for conservative lease-scoped cleanup but can neither overwrite nor
invalidate an older recovery point.

Production edit commands cannot borrow the canonical document mutably. They
edit and validate a detached candidate through `AuthoringSession`. The Session
stores one Project validation certificate instead of a separate dependency
index or dirty-flag cache. Ordinary Sequence preparation consumes the candidate
and produces a `PreparedProjectSequenceReplacement` whose document and
certificate share one outer Sequence-list COW root. Complete identity/link,
Transition, and Audio Program rules always run; local validators reuse only
exact unchanged subtrees. The dependency certificate validates its strong
author baseline, default identity, active-target presence, nested references,
child-output obligations, and cycles.

Project-structural commands retain a detached complete-Project candidate because
they may add/remove Sequences, change Project-owned settings, or change
navigation. In either scope, revision arithmetic, structural exact-before
comparison, and semantic validation finish before History preparation. History
reads the already-validated Sequence from the prepared ticket; after History
commit, ticket consumption installs its paired document/certificate without
allocation or failure. Every Project replacement validates the detached
document contract. If its ordered Sequence bodies, default Sequence, and color
environment are exactly unchanged, a new outer certificate reuses the existing
strongly anchored Sequence/dependency evidence; structural, Sequence-body,
default, and Project color changes build a complete new certificate. Sequence
and Project change detection use
their typed structural equality contracts rather than serializing JSON as a
comparison mechanism. History admission plus candidate installation and
generation publication form one atomic operation. The actual Authoring Session
takes its execution-publication writer before replacing any canonical document,
History stack/pending command, revision, gesture or generation. All five real
paths (prepared Sequence, Project, gesture cancel, Undo and Redo) use that gate.
An old execution read guard therefore cannot install after authored state has
already changed while the old generation remains visible. Detached validation,
History cursor reservation and private footprint/cache preparation complete
before the writer; the guarded region only moves prepared owners and publishes
the existing canonical generation. Replaced document/certificate/History roots,
diagnostic callbacks and logs retire after the writer is released. A poisoned
execution gate still allows a validated author publication to complete, while
refusing every execution admission. Runtime-only state must not leak into
Project JSON unless it becomes an explicit Project contract.

History stores typed before/after `AuthoringSnapshot` roots. The author model's
copy-on-write allocations are shared between candidates and adjacent History
endpoints. Collection compiles each allocation into an immutable,
allocation-local descriptor containing its own logical charge and child edges;
one retained-allocation index reference-counts the reachable descriptor union
across Undo and Redo, so an allocation is charged exactly once while reachable
and its descriptor is retired when the final reference leaves both stacks.
The same versioned, conservative logical total includes command, description,
affected-ID, and per-entry Arc-slot metadata. It intentionally does not claim
allocator-exact heap use or process RSS.

Record preparation overlays the new roots before applying branch-Redo removal
and budget eviction. It computes the complete checked 200-entry/256 MiB
candidate and reserves index/cache changes without mutating live History.
Commit rejects a stale History revision before publishing the stack state,
reference-count plan, or descriptor-cache updates. Undo and Redo move the same
typed command and therefore preserve retained bytes.

These implementation invariants are not performance acceptance. Large-Project
qualification uses the source-attested schema-10 protocol-v1 matrix and the
timing, locality, reversibility, deterministic History-charge, and native
Private Commit gates defined in [Timeline Model](timeline-model.md).
Deterministic History charge and process memory remain independent evidence;
Working Set is diagnostic only, and a recorded result never transfers authority
to a later source revision.

An authoring transaction that cannot be retained is a History barrier, not a
hole that old complete snapshots may cross. Admission retires every reachable
Undo and Redo root before publishing the unretained commit, and diagnostics
separate configured zero-entry retention from a command that exceeds the byte
budget. If retention later resumes, Undo can reach only a state authored after
that barrier.

## Selection

`SelectionState` is the single source of truth for selected tracks, clips, effect, and mask. Inspector, timeline, viewer, and node graph must coordinate through this state rather than keeping panel-local copies.

Selection/navigation updates that follow a user command may be immediate UI
state changes and should not create a second undo entry unless the selected
object itself is edited. `EnterNested` and `ReplaceRoot` are distinct Session
operations: the former records a validated parent return edge; the latter
clears all nested ancestry. Project restore preserves the current target when
it still belongs to the restored collection and otherwise uses that restored
document's validated active fallback.

## Floating author values in JSON

The workspace JSON dependency enables exact floating round trips. Finite Double
and Float parameter values retain their IEEE bit patterns through JSON text,
including signed zero, subnormal values and finite limits. Actual `.mdp` archive
save/reopen tests also bind audio gain bits. Approximate decimal parsing must not
change author values, automation or processor signatures during persistence;
individual fields do not compensate with tolerances or alternate JSON parsers.
This changes JSON decoding only, not media sample/frame formats or DSP precision.
A paired local Windows parser observation used 234,257 bytes containing 9,994
assorted finite Double values, 200 decodes per run, and three old/precise pairs.
Median time per decode was 0.502 ms versus 0.824 ms. This is parser CPU evidence,
not realtime or cross-vendor qualification; audio sample transport and per-block
Worker commands remain binary.

## Test runtime isolation

Media Asset mutation revision/publication tests bind the real missing-helper
failure path explicitly, so worker state-machine evidence does not depend on
FFmpeg helper discovery or external process startup latency. Production execution
still discovers and invokes the packaged probe helper.

App unit tests allocate a process-unique runtime namespace, independent of recycled
operating-system PIDs. Recovery crash subprocesses explicitly inherit that namespace
so they exercise the same durable authority as their parent. Existing unmarked
runtime parents remain inert; test isolation never grants ownership to abandoned
fixtures or weakens production directory validation.

## Asset Library

The project runtime contains one immutable
`library-generation-<uuid>/index.db` for each live or not-yet-collectable
Project Library Generation. On save, a consistent SQLite snapshot is streamed
to the archive entry `library/index.db`; on open that entry is extracted into a
fresh runtime generation. Timeline clips reference assets by `AssetId`.

An Asset row is a Project-contained strong record, not a disposable cache
entry. Ordinary product removal changes only Asset Library membership:
`retired_at` hides the row from `list_assets`/folder listings while
`get_asset(AssetId)` continues to resolve the complete identity, expected
media/Component contract, interpretation, and recoverable provider binding.
Timeline placements across every Sequence, Project proxy-mode membership, and
Undo/Redo endpoints are unchanged. Consequently a retired but online record
continues to execute, a retired offline binding remains diagnosable/relinkable,
and a missing row is a broken Project relation rather than an offline state.
Retirement is an Asset Library transaction rather than an Author Transaction.
It therefore creates no Sequence/Project History entry: the next Undo/Redo
targets the preceding Author Transaction and leaves the Library membership
retired. Reimporting the same canonical concrete path is the current restoration
operation and preserves the same `AssetId`.

`commit_media_probe_with` keeps a new or refreshed file row inside the same
SQLite transaction while a dependent operation examines the staged `AssetRecord`.
An error from that operation rolls back the row entirely, including folder and
membership changes for a path already present in the Library. The callback
must not re-enter `AssetLibrary`, because the database lock remains held.
Timeline placement prepares its Authoring Session edit inside that callback
and installs it only after SQLite commits. Coupled publication preserves an
existing Asset's folder when there is no explicit folder target. The Library
records the highest coupled revision before releasing its database lock;
`snapshot_database` rejects a persistence request whose author document was
captured before that revision. Ordinary forward drift from independent Asset
imports remains allowed.

Single and multi-selection removal share one Library transaction. It
deduplicates and preflights every requested visible Asset and folder before
retiring any row, unlinks surviving rows from the complete removed folder
closure, then commits once. Notifications publish only after that commit.
There is deliberately no record-level physical-purge Interface: Project
Document plus both History stacks do not yet share a
transaction authority with SQLite, so exposing purge would permit an Undo
endpoint to outlive its strong record. New Projects instead allocate a fresh
unique Library Generation; the Asset Library exposes no destructive record
reset or per-record purge Interface.

`AssetLibrary` creates and then canonicalizes its root once and retains the
database identity as an ordinary native `PathBuf`. File-backed Asset candidates
likewise canonicalize the existing source once and require lossless UTF-8 for
the current SQLite TEXT schema. Row decoding fails closed on relative paths,
dot/parent traversal, device namespaces, non-file verbatim namespaces, or
non-ordinary spelling; offline media does not weaken that admission.

`canonical_asset_file_path` is the public normalization boundary for callers
that must compare an existing candidate or completed output with
`AssetRecord::file_path`. On Windows it removes the `\\?\` physical-I/O
spelling after canonicalization, matching the ordinary namespace persisted by
the Library; direct comparison with `std::fs::canonicalize` output is forbidden
because two spellings of one file must not become distinct author identities.

Windows verbatim prefixes are not persisted into Project data, manifests,
runtime allocation identity, or Asset records. Immediately before opening the
live database or an opaque backup sibling through SQLite, the Asset Adapter
projects an ordinary absolute drive path to `\\?\...` and an ordinary absolute
UNC path to `\\?\UNC\...`. This physical Win32-VFS adaptation keeps
`index.db-journal`, `index.db-wal`, and `index.db-shm` usable beyond legacy
`MAX_PATH`. Incoming drive/UNC verbatim paths normalize back to ordinary
identity; device and non-file namespaces are rejected. Non-Windows paths pass
through unchanged.

Archive construction is a low-peak-memory persistence Module. The canonical
Manifest and Project document serialize directly into their `ZipWriter`
entries, while the SQLite snapshot is copied from a cloned retained handle to
the exact identity-reclaimed object; its opaque pathname is never reopened.
None of the three payloads is first materialized as a second complete byte
buffer.
The Project and Library entries opt into ZIP64 before streaming begins, so
crossing the classic 32-bit ZIP size boundary cannot fail after most of a large
entry has already been written. ZIP64 capability is independent from open
admission: a caller may deliberately choose a larger read budget for an
exceptional Project without changing the file format.
One streaming writer records the exact uncompressed length and SHA-256 of every
byte accepted by each entry. Before atomic publication, the verifier retains a
clone of that exact filesystem object, requires the archive-v1 entry set, and
streams every required entry to EOF, checking its declared and observed length
plus SHA-256 against construction evidence. Reading through EOF is mandatory
because it also exercises the ZIP CRC. The Module then streams the complete
archive through the same object to prove whole-file length and SHA-256. It
deliberately does not deserialize a second `ProjectDocument`: author validation
occurred before construction, and no pathname reopen is required to prove the
constructed bytes.

Archive Open is a deep single-consumption Module. Its
`PreparedProjectArchive` Interface accepts one retained file object plus a
`ProjectArchiveReadBudget`, first admits the compressed file length, then
requires exactly the three archive-v1 entries with no duplicate, directory, or
extra entry. It admits each declared uncompressed length before parsing or
copying. Bounded counting readers also prove actual bytes equal the ZIP
declaration and never cross the per-entry limit; reading the Library through EOF
exercises CRC before publication into the runtime generation. The ordinary
default is 2 GiB compressed, 64 KiB Manifest, 768 MiB Project JSON, and
1.5 GiB Library. These are resource-admission limits, not a media-duration
formula or a minimum-memory concurrency promise; callers may supply another
explicit budget.

Preparation validates the Manifest and fully deserializes the canonical
`ProjectDocument` exactly once, then exposes only its stable `ProjectId`.
Ordinary Open uses that identity to claim the paired Project Runtime Lease;
Recovery compares it with the Lease already acquired from the separately
authorized candidate. Both then consume the same ticket to extract SQLite into
the fresh, still-uninstalled Project Library Generation. Convenience
document-only/load functions delegate to this Module. Once an ordinary source
or exact verified Recovery staging object enters the archive-loader Interface,
the lifecycle never performs a Project preflight deserialization followed by a
second load deserialization.

Library extraction creates one exclusive direct sibling staging file. Its RAII
owner retains filesystem-object identity, streams and syncs the complete entry,
and atomically replaces `index.db` only after byte-count and CRC acceptance.
Failure removes only the still-identical staging object and cannot modify an
existing runtime Library target.

Generated assets such as adjustment layers and solid colors are represented by
the closed `AssetSource::Generated` variant. They have neither a physical path,
a file fingerprint, nor media probe facts. The SQLite Implementation may retain
an opaque legacy uniqueness key, but that value never crosses the Asset Library
Interface as file-backed authority.
Basic Title is deliberately different: it is closed Sequence-local Clip content
and creates no Asset Library row.

The current Library schema stores the `audio_components` catalog beside probe
metadata, user interpretation, and complete authorizing source-revision
evidence. The catalog owns stable logical audio Component IDs and conservative
physical-stream signatures. Timeline and Project JSON never persist FFmpeg
stream indices; Export copies validated reachable selections into its immutable
execution snapshot. Explicit stream repair is committed atomically with
refreshed probe and fingerprint evidence while preserving the logical Component
ID.
Automatic reconcile does not retarget an existing ID or create physical-stream
aliases; only an explicit rebind may alias a stream, so another Project's stable
reference never has to be deleted as a side effect of repair. A separate refresh
operation re-probes and conservatively reconciles current candidates without
retargeting; this is required before selecting a newly discovered stream whose
index was absent from stored metadata.

Library schema v5 retains nullable `retired_at` as the sole persisted membership
state and canonicalizes native audio layouts onto `AudioChannelLayout` without
a parallel standard-layout enum. Existing records without a retirement
timestamp remain visible.
Retirement never clears a path, probe, source fingerprint, Component catalog,
or interpretation, and ordinary list filtering never weakens identity lookup.

`mondrian-core::MediaProbeSnapshot` and `MediaFileFingerprint` are the stable
foundation-owned persistence contract. The concrete FFmpeg Adapter lives in
`mondrian-media` and returns that contract through `probe_media_info`; the Asset
Library neither links FFmpeg nor initiates probing. Its mutation Seam accepts
one validated immutable `AssetMediaProbeCandidate`, rechecks the physical
fingerprint at commit, and publishes Asset identity, probe facts, Component
catalog, and optional target folder in one SQLite transaction. Relink and
Component repair use the same candidate rule.
The probe snapshot deliberately contains no path or fingerprint: `AssetSource`
owns the canonical path and the candidate is the only value that closes path,
fingerprint, and probe facts into one commit.

Persisted video sampling fields may retain a storage fallback when the concrete
decoder reports a pixel format that the stable contract cannot represent. Such
a fallback is never execution evidence. Consumers must obtain the single
`VideoStreamInfo::proven_sampling()` projection before selecting a native
surface, choosing proxy precision, or concluding that Alpha is absent. Missing
or internally inconsistent evidence fails closed before Preview decode or
proxy generation until a fresh probe can prove a supported sampling contract.
This avoids silently reducing unknown precision or possible Alpha without
changing the persistence schema.
The stable `PixelFormat` contract represents common planar YUV/GBR/GBRA and
packed/two-plane 10/12/16-bit little-endian formats explicitly. Its bit depth,
RGB/YCbCr family, and Alpha facts are canonical probe values; execution adapters
may derive a hardware packing candidate from them but cannot rewrite the stored
sampling identity to match device capabilities.

The current `MediaFileFingerprint` is one internally consistent open-file
revision observation: length, second/nanosecond modification time, filesystem
object identity, and that object's filesystem-owned change generation must all
be present and equal before cache, stream-binding, or Session reuse is
authorized. Unix uses device/inode plus inode-change time; Windows uses volume
serial/file ID plus handle-observed change time. Unsupported filesystems or any
missing evidence produce a partial fingerprint whose `authorizes_reuse()` is
false rather than falling back to length and mtime. This value is conservative
source-revision evidence, not a cryptographic content hash or durable
filesystem identity, but a same-length replacement or restored mtime cannot
masquerade as the admitted revision under the complete contract.

Schema migrations never combine old probe JSON with a newly observed file
fingerprint. Upgrading pre-v3 state retains logical Component IDs but clears the
authorizing fingerprint, so the record reports `needs_reprobe` and all physical
bindings fail closed until one coherent fresh candidate is committed.

## Format Evolution

The current document layout intentionally stays single-document:

```text
manifest.json
project.json
library/index.db
```

Archive `format_version`, document `schema_version`, and embedded library
`PRAGMA user_version` are independent contracts. `manifest.json` records the
expected library schema version in addition to archive layout. The [Project constants](../../crates/mondrian-project/src/lib.rs)
define the accepted versions. This revision writes archive 1, document 43
and library 6. The reader admits document versions 31 through 43 through
the [document migration registry](../../crates/mondrian-project/src/document_migration.rs).
Each older source version has one explicit route. Routes may converge.
Registration checks contiguous source coverage and forward progress. Execution
checks the destination version after each step.

Archive and document JSON pass through separate version registries before typed
deserialization. The ordinary current-schema path streams each JSON ZIP entry
through a bounded reader directly into its typed Manifest or
`ProjectDocument`; exact entry-set and read-budget admission precede parsing.
The value-based registry remains the explicit seam for future migrations
without imposing its peak-memory cost on current Projects.

The current document persists the
Project-owned color environment and future-Sequence template, exact rational
`TimelineTime`, canonical signal layouts and channel mappings, typed Routes and
processor schemas, canonical proxy membership, closed `ClipContent`,
multi-member link groups, strong visual Transitions, complete Mask properties
with stable shape-key identities and explicit interpolation, complete Basic
Title properties, a Clip-local visual author origin, closed Sequence `color`
and `delivery` structures, and one tagged `ClipSourceTimeMap` whose constant
variant persists exact origin, signed scale, and covering/strict-predecessor
sampling boundary while deriving its terminal boundary from duration. The
document also persists explicit Sequence-owned Dynamic HDR state (`Omit`
plus an empty Program catalog by default), bounded format-specific analyzed
Program/Shot payloads, immutable analysis provenance, and strong Remake
references. Deserialization does not use a hidden serde default. The document also persists
each media Clip's optional bounded editorial-source identity (reel,
exact SMPTE source reference, and foreign item key) inside
`MediaInterpretation`; it never promotes those interchange facts into Asset or
placement identity. Unknown versions and unsupported schema combinations fail
closed. See [document version history](../specs/project-file-format.md#document-version-history)
for the explicit title and named image input migrations.

SQLite schema ownership remains in `mondrian-assets`; the current version is
v6. Its ordered `PRAGMA user_version` registry applies each step in one
transaction, validates the resulting tables and columns, and rolls back both
DDL and version on failure. SQLite migrates only the extracted runtime copy;
opening never rewrites the source `.mdp`.

Future split-entry layouts require an archive migration and a new
`format_version`; persisted author-shape changes require an explicit document
schema decision and round-trip fixtures. A schema number advances only when
the complete current semantics are represented, validated, and covered by
save/reopen tests.

Checked current-document and pre-current SQLite fixtures must cover idempotent
open, migration where supported, save, reopen, and semantic fingerprint
retention.

Continuous parameter interaction history belongs to AuthoringSession. Its
Sequence/generation lease and independently bounded pending history command are
ephemeral and are not serialized into .mdp files. Each live update commits
canonical state independently, allowing saved snapshots to represent the exact
current value. Pending history retains original and latest endpoints without
altering completed Undo/Redo stacks. Finish admits one changed command using the
ordinary retention policy; net-zero finish preserves the original Redo branch.

Cancellation validates the current author source and restores the exact original
Sequence with a fresh revision and author generation. It releases pending roots
without changing completed history or eviction counters. An intervening command
accepts the pending interaction atomically and invalidates its lease. Failed
preparation, budget admission or validation leaves author state and both history
ledgers unchanged. Disabled or insufficient Undo retention does not disable
cancellation: pending origin admission has its own explicit byte budget.

### External resources and portable packages

The document persists external processor resources as platform-tagged native
units, complete ordered channel-contract lists and precise double/integer
compound author values. Non-Unicode native filenames survive save/reopen exactly.
Portable package version 2 uses the same representation for original source
bindings; only the copied destination is a local safe relative package path.
Resource rebinding matches original metadata without opening the original path.
Media Library source coordinates and OCIO source metadata remain exact UTF-8;
their boundary rejects ambiguous cross-platform text coordinates and excludes
resource-only paths which have no exact Unicode representation. The Library
transaction accepts source strings directly and opens only verified local
bundled targets, preserving Asset identity and refreshing file fingerprints.

Resource reference identity compares exact native spelling, including dotted
components and separator spellings. Local `OsString` storage borrows a `Path`
or transfers its existing buffer into `PathBuf` at the execution seam without
copying filename units. Package inventory copies one canonical file while
retaining every exact source coordinate for foreign-platform rebinding.


Precise compound values retain their type, full component precision, defaults,
parameter identities and authored keys through validated `.mdp` publication and
fresh archive reads. Portable packages use the canonical project payload. The durable
channel-contract integration test covers all six compound types, signed i32
extremes and doubles that cannot be represented by Float32.

Exact endurance fixture installation and its machine-plan imports share the
same `test`/`validation` compilation boundary. Ordinary project lifecycle and
the default `mondrian` product entrypoint do not depend on the optional
qualification modules. The CI platform matrix builds that default entrypoint
explicitly, independently of the validation binaries and test configuration.

Visual property validation rejects nonfinite controls and normalized time controls
on the wrong side or outside their segment before a document can execute or
publish. The channel-contract integration test injects finite invalid serialized
controls into an otherwise valid canonical document, then calls the real archive
writer against an existing Unicode `.mdp`. Rejection preserves the original
bytes, leaves no sibling temporary archive, and the original file still reopens
with unchanged typed effect state and midpoint evaluation. This qualifies
canonical document admission/publication, not plugin or LUT rendering.

### Numeric curve control persistence

Visual channels persist the same exact owner-time seconds and absolute
parameter-value offsets as audio numeric controls. `DefaultBezier` persists flat
one-third-span intent for unconnected endpoints. Project validation rejects
wrong-side, over-span, nonfinite/unrepresentable, and forged constrained controls
before archive publication. The alpha format has no old normalized handle
compatibility layer. Canonical control coordinates, mode and key identity remain
author data across durable save/reopen.

### Read-only temporal control projections

AnimatedProperty::channel_keyframe_handle resolves a typed control by canonical
channel/key identity and temporal side; Linear/Hold or absent-neighbor sides have
no visible handle. DefaultBezier retains its exact one-third-span flat intent.
ExactAutomationCurve::keyframe_handle resolves the same stored/default control
used by its segment evaluator. These methods do not create author state or add a
second interpolation model. Product handle gestures retain ExactBezierHandle's
owner-time and world-value coordinates; persisted curves and constrained tangent
admission remain the existing canonical contracts.
### Ordered temporal control reads

TemporalBezierControl is an ephemeral read projection, with stable key identity,
exact owner time, world value, neighbor time and canonical resolved handle. It
is not persisted author data. AnimatedProperty::channel_keyframe_controls and
ExactAutomationCurve::keyframe_controls visit keys once in time order, incoming
before outgoing, using the same resolver as single-ID handle reads. Default
control rounding and Hold/Linear suppression are unchanged. Neither path
normalizes or mutates the author snapshot.


### Exact integer channel authorship

Canonical channel keys now carry a discriminated Number(f64) or Integer(i64)
author value. Integer Hold keys retain every bit through edits, archive snapshots,
readback and prepared execution queries. The document reader never infers
integer author values from a floating-point representation.

### Native audio author gesture boundary

NativeAudioAuthorGesture is issued by the existing AuthoringSession and retains
only exact session/sequence/group/owner/definition identities. Scope owners carry
their concrete Component occurrence. Begin publishes no author change; updates
use the native kind of the existing Sequence gesture and targeted Timeline operation; End and Cancel
use the existing bounded history. Parameters and opaque state within one native
group share one Undo/Redo restore point, and unrelated author commits invalidate
late updates or cancellation. Save must settle the group before snapshotting.

This handle is author admission only. It does not prove a child native object,
callback origin, renderer/plan/epoch, ordered complete event source, or runtime
installation lease. The product adapter must validate all those before applying
callbacks. Explicit `Unkeyed` callbacks refuse existing keys; `AtOwnerTime`
writes carry a qualified exact canonical domain and preserve the complete
author curve through ordinary automation admission. Product origin proof,
same-live canonical Plan handoff and exact native delivery acknowledgement
remain required; committing author state alone does not update a live DSP Plan. This author layer introduces no editor window,
controller copy, event queue, opaque replay checkpoint, or second history.


## Native author completion barrier

The sole Sequence gesture distinguishes an ordinary interactive edit from a
native state whose terminal configuration is still pending. Live native values
remain validated Session commits in the same bounded group. Ordinary Sequence
or Project edits, Undo/Redo, gesture start/end, Sequence navigation and persistence
snapshot admission refuse before running caller closures while that state is
incomplete. The product must deliver a coherent control-side final configuration
for the exact ordered native source/installed owner or explicitly cancel it.
An unrelated action never invents an End or silently saves scalar edits with an
older opaque seed. Read-only UI/execution observation still uses canonical state.

Native updates require the existing prepared History candidate to retain this
group's reversible origin before installation. A disabled/oversize history
admission refuses atomically instead of accepting an unretained native edit and
sealing an unretained command. Ordinary interactive history policy is unchanged.
Final native completion atomically applies its mandatory opaque configuration
with the current parameter endpoint, then seals one existing group. Cancel uses
that same retained origin and does not create a second history or rollback an
independent author change. Author handles still do not prove runtime ownership;
exact native source/install admission and physical GUI qualification are separate.

### Persisted native parameter reference absence

The current audio parameter format requires the `automation` field. A curve
object is a host reference; explicit JSON `null` is its absence. There is no
compatibility parser for an omitted field or parallel persisted current value.
Stable schemas and native opaque configuration remain in the same canonical
processor. Native reference removal uses the existing bounded author group and
history candidate; Undo/Redo restores its exact curve/absence and opaque seed.
The ordinary coherent Session snapshot and durable `.mdp` publication preserve
that distinction on reopening. An unsettled native-state group still blocks
save admission.
