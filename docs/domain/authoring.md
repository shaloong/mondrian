# Authoring and Timeline

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-editor-state / mondrian-timeline. Related architecture: [timeline-model](../architecture/timeline-model.md), [project-model](../architecture/project-model.md).

## Vocabulary

### Source Sample Target

One exact source-local `TimelineTime` plus a half-open sampling boundary. `Covering` selects the grid cell containing the target; `StrictPredecessor` selects the cell immediately before an exclusive reverse boundary. The target remains intact through Timeline, prepared visual/audio schedules, Preview, Export, cache identity, and nesting until the declared physical or child Evaluation Grid consumes the boundary exactly once. A zero-rate hold retains the boundary of the picture it captured.
_Avoid_: Naked source time, nearest frame, epsilon before boundary, decoder-specific reverse flag, App-inferred source frame rate

### Timeline Time

A normalized exact rational offset interpreted within its owner's declared Authoring Time Domain, independent of frame, sample, or display grids.
_Avoid_: Frame number as universal time, floating-point seconds, fixed subframe ticks

### Sequence Author Revision

A persisted nonzero monotonic generation of one stable Sequence identity. Every committed Author Transaction that changes that Sequence, plus Undo or Redo that restores its content, advances it. Project-only transactions, file-save attempts, and playhead-only navigation do not rewrite it; Project-wide execution invalidation uses Author Generation plus the exact resolved Project semantics.
_Avoid_: Project document save revision, frame-demand sequence, content hash presented as a transaction generation

### Authoring Time Domain

The coordinate origin and mapping owned by a Sequence, Clip, Audio Component Edit, Audio Processing Scope, Transition, source, or other time-bearing author entity.
_Avoid_: Renderer frame grid, audio block, implicit clip-local flag

### Time Transform

A validated exact mapping between two Authoring Time Domains created by placement, trimming, speed mapping, or nesting.
_Avoid_: Rewriting a time base, floating-point seconds bridge, implicit cross-domain comparison

### Evaluation Grid

The consumer-specific frame, shutter-sample, audio-sample, or parameter-event instants at which authored semantics are evaluated.
_Avoid_: Persisted authoring time base, UI snap setting

### Display Timecode

A presentation contract for formatting timeline positions with a start offset, nominal rate, and drop/non-drop-frame rules.
_Avoid_: Timeline storage coordinate, arithmetic duration, Clock Master

### Strong Entity Reference

A typed reference that must resolve inside its owning validation closure before a snapshot can exist. That closure is Sequence-local for local entities and the Project dependency closure for Project-contained nested Sequence/output references.
_Avoid_: Missing local node or Project-contained nested Sequence/output treated as runtime availability

### Recoverable Dependency Reference

A stable reference to media, a native-format plugin, font, or another real-world provider binding outside the closed Project author graph that retains its expected contract while the current binding remains derived.
An Asset Library record is a Project-contained strong entity; only the concrete source/component provider binding inside it is recoverable. A missing Project-owned Asset record is not an offline-media condition.
_Avoid_: Missing internal Route endpoint, missing Project-contained Asset or nested Sequence/output, persisted resolved flag

### Asset Library Membership

The user-visible inclusion of one strong Project Asset record in ordinary Library/bin listings. Retirement is one Asset Library transaction, not an Author Transaction: it changes only this membership, so the complete record, expected contract, recoverable provider binding, every Timeline placement, Project proxy intent, and Undo/Redo endpoint remain valid. Sequence/Project Undo and Redo neither hide nor restore Library membership; the next Undo/Redo still targets the preceding Author Transaction while the record remains retired. Reimporting the same concrete path is the current restoration operation and preserves the same record identity. Record-level physical purge is not a product operation until one authority can prove the Asset absent from the current Project and both History stacks.
_Avoid_: Deleting a strong record, recording Library retirement in Sequence/Project History, removing Clips as a Library side effect, missing row treated as offline, per-item partial batch

### Authoring Session

The sole mutable authority for one open Project lifetime: canonical Project Document, Asset Library authority, Sequence navigation, bounded project-wide history, author generation, and manual/autosave baselines.
_Avoid_: AppState fields mirroring Project data, mutable renderer snapshot, active-Sequence-only history

### Sequence Author Contract Certificate

Opaque, process-local evidence that one exact immutable Sequence snapshot satisfied the sole local author-contract validator in one exact Project Color Environment. Replacement preparation proves the exact baseline and a newer revision, always reruns global identity/link, Transition, and Audio Program rules, and may skip only unchanged local Track/Clip/Effect/Mask subtrees.
_Avoid_: Serialized proof, allocation ID as correctness evidence, dirty flags, partial validator that can accept a state rejected by the full path

### Sequence Dependency Certificate

Opaque, non-serialized cross-Sequence evidence containing private nesting/output facts and a strong reference to the exact canonical `AuthoringList<Sequence>` COW root that produced them. Active navigation is not anchored but must resolve. Full and incremental paths share one extractor/checker; changed fact inputs detach while the certificate lives, and any stale author baseline fails before fact reuse.
_Avoid_: Body-free index with allocation-keyed facts, persisted dependency graph, scanning unrelated Clips for one Sequence edit, revision-only freshness, second nesting interpretation

### Project Authoring Validation Certificate

The Authoring Session's sole opaque validation evidence, combining every Sequence Author Contract Certificate with one Sequence Dependency Certificate. It is non-serialized, non-cloneable, absent from History/execution, and installed only as the pair returned with its exact validated Project document.
_Avoid_: Separate Session dependency cache, author-state getter, certificate in Project JSON or Undo endpoints, document and certificate assembled from different outer COW roots

### Author Generation

A process-local monotonic identity assigned to every committed Project author state in one Authoring Session. It is neither a Sequence execution revision nor a successful-save revision.
_Avoid_: Document revision, Sequence revision, frame generation

### Author Transaction

A detached transformation of either one Sequence or the complete Project Document. Sequence-scoped validation consumes its candidate into one prepared document/certificate ticket before History preparation; History then reads the ticket's validated replacement and, after commit, the paired document/certificate installs without failure. The Project-scoped Interface accepts, normalizes, fully validates, and installs one complete detached document with a rebuilt Project Authoring Validation Certificate. Revision arithmetic, exact-before checks, semantic validation, and all fallible preparation precede the commit boundary.
_Avoid_: Mutate then record, best-effort rollback, UI-owned command side effect, treating a scoped History payload as the Project transaction Interface

### Project Restore Point

The typed before/after History endpoint for one structural Project transaction. It retains Project identity and Project-owned author fields, canonical Sequence order/default and the structural active fallback, plus exact body-or-absence state only for the transaction's affected Sequence identities. It excludes successful-publication evidence, materializes a complete candidate only after the current document matches the contiguous source endpoint, reuses current unaffected Sequence bodies, and preserves valid current navigation.
_Avoid_: Complete `ProjectDocument` History payload, sparse edit command, command replay, a second delta author model, rolling back document revision, save-updated metadata, or valid active-Sequence navigation

### Clip Content

The one closed payload that identifies a Clip placement as Media, Adjustment Layer, Nested Sequence, Solid Color, or Basic Title and carries only that variant's external references, interpretation data, or generated-source author state.
_Avoid_: Parallel Clip kind/asset/nested/color/title fields, fake Asset ID for a nested Sequence or generated source

### File-backed Still Asset

An Asset Library picture identity whose probe proves exactly one physical
picture frame. Its Timeline placement remains ordinary Media content but
carries a zero-rate source Time Transform, so placement duration is editable
while every evaluation samples the same source instant.
_Avoid_: Fabricated video duration, a second still-only Clip payload, repeating
EOF frames as implicit hold semantics, classifying multi-frame or unknown-frame
image content as a still

### Picture Source Extent

One immutable admission fact for a concrete picture source: either an Asset
Library-classified `StillImage` that may be held for arbitrary before/after
handle demand, or one
exact non-empty half-open Timeline Time range. File-backed Export evidence stores
this fact beside the same selected video-stream identity and source fingerprint;
a nested Sequence supplies its zero-based exact output range from the same
frozen Sequence revision. The Timeline's pure selected-Transition validator
consumes these facts without live Asset Library, Project, filesystem, or FFmpeg
access.
_Avoid_: `None` meaning Still/generated/unresolved at once, fabricated still
duration, container duration substituted for video-stream duration, visually
static nested output classified as Still, `total_frames == 1` granting Still
authority to a Movie, live dependency lookup after snapshot capture

### Clip Visual Author Time

The stable exact Clip-local coordinate used by every Clip-owned visual property: Transform, Opacity, visual Effects, Masks, and generated visual content. Moving a Clip or changing its source selection/speed preserves this coordinate; trimming away the in edge, splitting, or creating a right-hand fragment advances the visible `clip_time_in` by the removed placement duration.
_Avoid_: Sequence time used directly for Clip properties, source time used as visual automation time, independently chosen time domains per visual subsystem

### Basic Title

A Sequence-local generated Clip content type whose closed definition-backed Property Bag is evaluated in Clip Visual Author Time and rasterized as tightly cropped straight-alpha working-linear picture before the ordinary Clip transform/effect/mask/composite path.
_Avoid_: Asset-library text generator, renderer-only TextLayer, text Effect, implicit system-font fallback

### Basic Title Font Dependency

The exact requested system font family/weight/style plus the resolved face bytes/index fingerprint used by one generation Session. Preview binds and revalidates the live catalog within its generation. Export resolves selected queries at queue admission, deduplicates and retains exact source bytes under a hard grant, then constructs a font database containing only those bytes; later system-font changes cannot alter the job. Missing families, inaccessible bytes, byte-budget overflow, or an undeclared fallback face are recoverable execution blockers and never authorize visually different substitution.
_Avoid_: Font display name as output fingerprint, platform default fallback, silent emoji/CJK fallback chain

### Clip Link Group

A Sequence-local set identity shared by two or more Clip placements whose ordinary editorial selection and structural edits are synchronized.
_Avoid_: Pair pointer, linked-list chain, singleton group, media ownership relation

### Timeline Selection Edit

A closed Product intent whose operands are the current open-Session Clip selection and, when required, the current playhead. Link, Unlink, Trim-to-playhead, Roll-to-playhead, frame Slip/Slide, and batch Enabled changes resolve stable Clip identities at dispatch, preserve primary-first selection order where an anchor is semantic, expand complete Link Groups where structural synchronization applies, and share read-only admission with execution before one Author Transaction.
_Avoid_: Widget-carried selection snapshots, UI-only lock/trim guesses, partial linked edits, repeated values committed as success, one external action name per enum branch

### Timeline Clip Gesture

A closed direct Move or edge-Trim Product intent addressed by stable Clip/Track identities plus one explicit frame-grid position. The App's deep gesture Module lowers that coordinate once, derives Track kind from current author state, expands complete Link Groups, validates every source/destination lock and boundary, and prepares the complete mutation before one Author Transaction. A linked Move preserves exact member-relative Timeline Time, including sample-accurate audio offset, plus same-kind Track offset; if any destination falls outside its Track set the whole gesture fails rather than clamping or partially moving. For edge-Trim, the first explicitly addressed member of each Link Group is its anchor: its requested exact edge delta is clamped once against the complete group's common legal interval, then applied identically to every member. Existing offset/J/L edges therefore remain offset; this synchronized gesture does not create or independently change that offset. Stale identities, invalid grids, negative time, locked members, and semantic no-ops fail closed.
_Avoid_: Bare frame integer, copied video/audio boolean, display Track index, linked audio quantized to video frames, clamped linked Track offset, unordered anchor selection, per-member Trim clamp, implicit J/L edge alignment, sequential partial trim, stale member skipped as success, Widget-owned link or lock policy

### Timeline Edit Targeting

Per-open-editor-Session policy keyed by stable Sequence and Track identity. Target decides whether a structural edit cuts Track content; Sync-Lock independently decides whether downstream placements follow a program-time ripple. Both default on, are compiled into explicit command scopes, and are not renderable Sequence author state.
_Avoid_: Persisted Track flags, selected Track as implicit target, hidden expansion of a command scope, Sync-Lock treated as content selection

### Track Product Action

The sole product-operation Interface for Timeline Track creation, stable relative ordering, persistent Visibility/Mute/Lock authoring, and transient Target/Sync-Lock policy. Existing Tracks are addressed only by `TrackId`; ordering uses a same-kind stable anchor in canonical author order. Persistent controls enter one Author Transaction, while edit policy changes only the open Session.
_Avoid_: Display/list index as author address, redundant video/audio boolean beside `TrackId`, audio Visibility, video Mute, Target/Sync-Lock in Project History, repeated value reported as success

### Timeline Asset Placement

A closed Timeline Product intent that addresses one Asset, one existing Track, and one explicit frame-grid position. The App placement Module converts that coordinate exactly once, re-resolves Track kind and lock state from current author state, and derives compatible media placement from current Asset evidence before entering one Author Transaction.
_Avoid_: Copied video/audio booleans, display Track index, bare frame integer, Widget-owned media compatibility, separate drag/drop author path

### Range Edit

One atomic Lift or Extract over an exact half-open Sequence-time range and explicit content/ripple Track sets. Lift removes intersecting targeted content without changing program time; Extract removes it and closes the interval on its admitted ripple closure.
The Product Action carries only the closed edit kind and resolves the latest authored In/Out plus open-Session Target/Sync-Lock policy into this complete request at dispatch. Ruler-authored In/Out input carries an explicit frame grid and lowers once to canonical author time.
_Avoid_: Repeated per-Track deletes, Widget-owned ripple rules, copied stale range/Track snapshots, bare frame integers, silent cutting of untargeted Sync-Locked content, local PushForward collision mode

### Precompose Action

One Project-scoped Author Transaction that resolves the current stable-ID Clip selection, expands complete link groups, prepares the complete identity/lock/time/Track plan without mutation, projects selected author content into a new Nested Composition Sequence, and replaces only the represented video/audio placement kinds in the parent. Candidate construction detaches only affected Track Clip lists.
_Avoid_: Widget-built child graph, stale or partially resolved Clip identity, invisible video placement for audio-only content, separately committed child and parent edits, whole-Project COW detachment

### Video Transition

A Sequence-owned, typed two-input visual author entity with strong adjacent Clip endpoints, an exact Sequence-time interval, stable instance identity, and validated source-handle demand.
_Avoid_: Clip opacity preset, Track-owned transition, inferred overlap, clamped source request

### Video Transition Product Action

The closed App action algebra for selecting, creating, exact-range editing, and removing a Video Transition. External intent carries only stable Clip/Transition identities, an exact Sequence-local Timeline Time range when applicable, and an explicit source-handle policy. The Timeline panel Adapter lowers a frame-grid resize proposal once; the App authoring Module re-derives endpoint Track membership, lock state, current range, and source extents before one transaction. A no-op range write creates no History entry.

### Video Transition Handle Diagnostics Snapshot

An immutable, process-local observation prepared by the App's Video Transition Module for one exact Authoring Session, Project Author Generation, active Sequence revision, and Asset Library instance/revision. Timeline projection consumes the complete map once and never resolves source extents per Track or per UI row. It is diagnostic evidence only, never author state: unavailable external dependencies remain distinct from invalid in-memory author structure, and a preparation spanning an Asset Library revision change is not published for reuse.
_Avoid_: Timeline namespace string interpretation, persisted Track identity, bare start/end frame authority, implicit handle shortening, UI-owned source admission

## Relationships

- A **File-backed Still Asset** and a moving-image Asset both lower through `ClipContent::Media`; only the still constructor authors a zero-rate source hold. Preview, Thumbnail, Transition handle validation, Insert, trim, and Export consume that explicit time mapping instead of inferring stillness from extension at evaluation time.

- A **Media Decode Target** is one canonical nonnegative source-local **Timeline Time** retained unchanged by the Render Plan, Preview Frame Store key, Broker job, media request, and Export decode cache. Only an explicit media frame-rate override quantizes once onto its declared source Evaluation Grid; nested Sequence consumers project exact child-local time onto the child grid. The FFmpeg Adapter alone lowers the target to stream PTS with checked nearest rounding and the declared stream start PTS. Floating seconds and microsecond keys are not authority.

- Persisted timeline positions, ranges, automation keys, and temporal handles use **Timeline Time** in an explicit **Authoring Time Domain**; video frames and audio samples are derived **Evaluation Grids**, not competing author time systems.

- A **Sequence Author Revision** is the conservative invalidation generation for every author entity owned by that Sequence. Project document revision records successful file saves and can never substitute for it in Playback, Preview, audio compilation, or render-cache identity.

- One open Project has exactly one **Authoring Session**. Production UI and execution code receive read-only references or immutable snapshots and cannot borrow the canonical Project Document mutably.

- An **Author Transaction** edits a detached candidate. A Project transaction still enters through one complete detached `ProjectDocument`; the smaller **Project Restore Point** is only the History representation derived after exact scope validation. Failure leaves the canonical document, **Project Authoring Validation Certificate**, **Author Generation**, Sequence revisions, dirty state, and Undo/Redo stacks unchanged; success advances them as one commit.

- An ordinary Sequence-scoped **Author Transaction**, Undo, or Redo prepares and replaces only that Sequence's authored body. It verifies the exact **Sequence Author Contract Certificate** baseline/color context and newer revision; global identity/link, Transition, Audio Program, and **Sequence Dependency Certificate** rules still execute. One prepared ticket owns the next complete document and certificate on the same outer COW root. Only after ticket validation may History prepare; History commit is followed by infallible paired installation with revision high-water state and **Author Generation**. Every Project transaction or Project Undo/Redo validates the complete detached document before publication. When the exact ordered Sequence bodies, default Sequence, and Project color environment are unchanged, the new outer Project certificate reuses their already-anchored Sequence/dependency evidence; a structural, Sequence-body, default, or color change rebuilds the complete certificate.

- History charges the deduplicated union of immutable COW allocations once across Undo and Redo under the 200-entry/256 MiB contract. An unretained commit is an explicit correctness barrier that clears older Undo and branch Redo; deterministic History charge and native process-memory evidence remain independent fail-closed gates.

- Sequence navigation is explicit Session state. `EnterNested` appends one validated parent return edge; `ReplaceRoot` selects a direct target and clears the complete prior return path. Project restoration keeps the current active Sequence while it remains a valid member; only then may it adopt the restore point's validated structural fallback.

- A Project-scoped **Author Transaction** advances Author Generation exactly once and may change the active Sequence; a Sequence-scoped transaction additionally keeps the active Sequence identity stable and advances that Sequence revision exactly once. Evidence cannot apply the Sequence rule to Project navigation or creation.

- A **Precompose Action** commits parent replacement and child Sequence creation once. Video-only or audio-only input produces only that placement kind; linked A/V input produces one linked pair targeting the same nested Sequence.

- A **Timeline Asset Placement** carries no Track-kind snapshot. Availability and execution use the same authoritative placement preparation, and a position not exactly representable on the active Sequence grid is rejected rather than silently moved.

- Every Clip has exactly one **Clip Content** variant. Unknown or legacy parallel content fields fail current-schema loading rather than being ignored.

- Every non-null **Clip Link Group** has at least two members. Selection and commands expand a selected member to the complete set, validate all locked Tracks and zero-boundary constraints before mutation, and compact broken/singleton membership before commit. Explicit Link retains the sole existing group identity when adding unlinked members, creates a fresh identity when merging multiple groups, and never commits a no-op; Unlink clears every expanded group atomically.

- A **Video Transition** derives Track membership from its strong Clip endpoints. It persists no parallel Track identity, requires one exact shared cut, and projects its full interval into both source domains without clamping; insufficient source handles fail closed.

- A **Video Transition Product Action** is the sole product-operation Interface for Video Transition selection and authoring. Widget frame proposals become exact Sequence-local author time once at the App panel Adapter; Product dispatch never reconstructs the range from an implicit grid, and Create/SetRange/Remove revalidate current strong endpoints without cloning the complete Sequence candidate before the Author Transaction.

- A professional **Insert Edit** is one atomic Sequence edit over explicit target Tracks and Sync-Lock/ripple scope. Track Targeting and Sync-Lock are editor policy resolved into the request, not renderable Sequence author state. The edit opens one exact interval, splits crossing material, preserves coherent link groups, respects every lock, safely shifts downstream Transitions, explicitly rejects/removes intersected Transitions, and applies an explicit Sequence-time automation/navigation policy. The unrelated local collision mode is named `PushForward` and can never satisfy Insert semantics.

- One **Range Edit** receives **Timeline Edit Targeting** only as explicit content and ripple Track sets. Lift never ripples. Extract requires every content Track in its ripple set, may shift an untargeted Sync-Locked Track only when the removed interval contains no content there, and otherwise rejects without mutation. Clip/source/local-time fragmentation, complete link-group transforms, Transition disposition, Sequence-time automation ownership closure, playhead/In/Out collapse, author validation, and one Undo receipt are one transaction.

- A **Track Product Action** never transports a display index or media-kind snapshot for an existing Track. Move resolves a stable same-kind Before/After anchor against current author order; already-satisfied relations and repeated author/session controls are non-actions. Visibility is video-only, Mute is audio-only, Lock is shared, and Target/Sync-Lock never advance Author Generation or History.

- Undo and Redo restore author content but always advance the **Sequence Author Revision**; restored content can therefore never masquerade as the older live snapshot from which it originated.

- **Timeline Time** equality, ordering, arithmetic, and hashing use checked canonical rational semantics; serialized numerator/denominator field order can never define chronology.

- Timeline Times from different **Authoring Time Domains** cannot be compared or combined until an explicit **Time Transform** maps one domain into the other.

- Video automation and audio automation share the same exact curve and stable parameter-identity foundation; their Evaluation Grids, supported value types, and delivery cadence remain domain-specific.

- Moving one key's time and value is one atomic author mutation that preserves its `KeyframeId`, interpolation handles, and temporal flags. Collision, ambiguity, stale identity, or invalid schema state fails before an **Author Transaction** and cannot expose a remove-then-insert intermediate.

- One committed curve gesture produces at most one **Author Transaction**. Pointer motion is widget-local preview state; a Curve Editor emits one incremental Insert/Move/Delete intent on commit and never replaces an entire author curve.

- **Display Timecode** formats a Timeline Time but never owns it; changing drop-frame display or start timecode cannot move authored media.

- One Sequence persists exactly one position-display setting and resolves it with its video Evaluation Grid into one validated display contract shared by Viewer and Timeline ruler. Frames ignore the retained timecode origin; drop-frame is valid only for its exact supported rational rates, and neither negative positions nor SMPTE 24-hour label wrapping alter Timeline Time.

- Every **Strong Entity Reference** resolves before an authoring transaction commits; only a **Recoverable Dependency Reference** can produce a runtime resolution issue.

- Product Asset removal retires **Asset Library Membership** in one preflighted SQLite transaction and never edits a Sequence or Project proxy set. `get_asset` continues resolving retired records while ordinary listing hides them; a genuinely missing row fails closed as a broken strong reference.

- **Automation Follows Insert** is ownership-based: a rippled Track and Routes sourced from it follow; a Bus or Program Output follows only when every authored input follows. Clip/Scope-local automation remains in its local domain. Partial aggregate ownership never guesses.

- Every successful interchange inspection or preparation returns one versioned **Interchange Conformance Report** with pinned profile/direction, source/semantic/capability digests, stable owner-addressed findings, aggregate dispositions, and outcome. Blockers always fail; an allow-with-report policy can admit only non-blocking declared loss and never fabricates support.

- **Editorial Source Identity** is optional bounded media-interpretation metadata: reel name, exact SMPTE source reference, and foreign item identity. It supports conform and round trip but never replaces Asset identity, Clip placement, or canonical Timeline Time.
