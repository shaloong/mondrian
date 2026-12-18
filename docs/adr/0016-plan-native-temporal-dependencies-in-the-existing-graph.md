# Plan native temporal dependencies in the existing graph

Status: native temporal Filter Source implemented with finite Windows, Ubuntu
and Apple Silicon qualification. See the
[native plugin compatibility record](../dev/native-plugin-compatibility.md)
for current evidence and limits. This decision extends the existing graph
and invocation ownership within the project time model.

## Demand and execution authority

`EffectTemporalInputExtent` describes statically expanded IR demand.
`CURRENT_FRAME` does not grant late image access. A sealed processor factory
separately declares `requires_input_service`; that immutable declaration enters
complete/subtree identity and is checked for provider drift. Dynamic input uses
the original program, bank, working grant and `EffectProcessorControl`. Do not
invent an unbounded static window, another temporal interpreter or another
decoder/session/cache to satisfy it.

Historical input is the upstream graph at the requested author time, including
animated parameters, original Grade ordering and Clip masks. It is not a raw
media frame bypassing Effects. `PreparedEffectInput` carries a program-owned
proof: legacy stack slot or before/after Grade assignment plus Grade node. A
reused Grade, dense compiled ordinal or occurrence ID alone cannot select input.
`input_for_processor` also verifies that the concrete Custom node directly
consumes the Definition entering value. Synthetic mask/composition stages,
internal multi-node values and NoImage producers do not grant that capability.
Only ancestors of that input execute; the waiting Definition, unrelated branches,
downstream metadata builders and their DSP remain excluded.

Selection provenance is not GPU execution identity. GPU keys retain graph
semantics/contracts while excluding this selection metadata. Snapshot proofs
remain nontransferable even when equivalent GPU plans share. A factory must not
retain its own prepared program or source capability: that creates a strong
program/factory/program cycle. The normal factory borrows input per invocation.

## Time, sampling and image domain

OFX uses frames. Native double time is interpreted exactly with the original
rational author rate; an unrepresentable `TimelineTime` fails explicitly. The
original Clip/source mapper applies retime and the physical interpretation grid
once, including the half-open Source Sample Target boundary. Never substitute a
guessed grid or silently round a fractional native request.

Historical seeds use the originating Render Plan's exact Sequence evaluation
grid, including its doubled field grid. The retimed source grid is not seed
authority. Invert seconds-per-frame before frame-rate conversion; the existing
off-grid hash rule remains unchanged. Field-grid tests do not qualify native
interlaced image delivery or widen older full-temporal entry admission.

Extent, origin, PAR and sampling belong to the producer value, independently of
the Sequence/project canvas. Finite Media preparation first freezes the existing
time-expanded value program and complete mapped source wave, including signed
history/lookahead. Preview schedules that wave immediately. Only ROI/coverage
binding waits for actual producer extent/sampling; binding must not reevaluate
author state, replace time/seed or run DSP from an unbound closure. Do not use a
provisional canvas or serialize discovery behind the current frame. Proven
source-free programs keep an explicit owner output target.

Preview validates Ready samples; Export uses the decoder's exact aspect-fit
policy and resolved picture interpretation, then checks each decoded sample.
Unit Media retains the original CPU raster, including odd sizes. Varying source
domains refuse explicitly. Source picture mapping survives temporal pixel
replacement into the existing projected transform/cache identity. This introduces
no resampler. Title, nested and stack history retain their stated limitations.

## One Control and resource ledger

The scalar/adaptive engine exclusively borrows the existing processor bank,
retention limits and working grant. Session wrappers own generation changes and
complete output-cache publication; invocation input resolution does neither.
`with_input_service` scopes the actual direct-input stage and restores caller
bindings on success, error and unwind. Prepare/admit the complete simultaneous
source backing first, then restore the mutable service loan before upstream DSP
so nested processors can use it without aliasing. NoImage inherits no Source.

Deduct the waiting parent's active storage and all held native backing before
nested work; compose its peak in the same ledger. Already charged caller feedback
is the baseline: only newly added nested feedback consumes the remaining grant.
After nested owners are added, retention must reapply the original count/byte
ceilings. The bank retains one idle configuration per occurrence; raster/project,
format or recipe changes retire obsolete workers. Optional retention uses actual
recipe bytes and may be refused without invalidating a legal active render.

Source staging may keep a parent mapping for later invocations. The existing
bank grants its first use as transient storage and carries the actual capacity
in the instance's idle and active charges. The native worker receives the
ordinary read-only file manifest with current time, extent and format. The
pending delivery keeps its loan until a matching terminal or process settlement,
which governs both writes and release under memory pressure. A bank admission
may reclaim an idle mapping while preserving the native instance and author
state. Deliveries that cannot use the slot follow the ordinary transient path.

One original Control covers masks, copies, scalar kernels and Custom processors,
including heterogeneous CPU prefixes. Deadlines never renew; child deadlines may
only shorten them. Cancellation and stop reasons remain sticky. Preserve caller
observation, GUI/feedback occurrence and previously reserved receipts. Only new
successful prefix receipts enter completion; failure/unwind drops partial facts
without dropping caller facts or publishing completion. Static frontier grants
do not reserve arbitrary dynamic Source demand: admit it from the same remaining
grant. The legacy standalone entry remains unobserved.
Preview checks the Source wait owner around producer admission and before
replying. If a producer call observes cancellation or expiry, the provider
retires the batch before polling any further dependency.

A frame deadline may leave a quiescent independent CPU worker in the
original bank when the attempted call has not advanced its native
publication serial or handed off Source backing. Parent-only staging
consumes no serial. The first native Render control bytes advance it, and a
partial Render packet requires retirement. The bank checks the exact
resource key and grant on retention and reuse. The expired request
publishes only its stop. A submitted independent CPU frame also permits
retention when the matching terminal, binary identity and complete output
all pass admission and only the scheduler's final publication check expires.
The adapter binds the proof to that attempt's exact serial and discards
its output and feedback. The bank requires the immediate successor of
the original serial and applies its usual key and grants. Open or
user-edited GUI invocations, generation cancellation and incomplete or
unverified submitted work follow the ordinary retirement path.

A submitted independent CPU invocation can transfer retirement to the existing
resource-bank worker after scheduler expiry at a complete outgoing packet
boundary. The original process, decoder cursor and active backing stay charged
against that bank through destruction. Retirement sends only the original
Cancel, accepts matching terminals and releases their backing. It has no
Source, GUI or output publication authority and no reusable processor is
returned to the bank. The existing cleanup deadline starts at handoff.
Insufficient count or byte budget uses ordinary teardown. Admission can refuse
while these bytes are charged without waiting for this retirement.

The same residency slot may hold the supervised startup of an
independent CPU processor from listener admission through Ready, including
the accepted handshake and partial Prepare. Each frame uses its own owner
deadline to wait under the original absolute startup limit. The next
authorized attempt resumes that process and its saved transport cursors.
Generation cancellation retires the pending startup. Startup exposes no native owner to
Viewer actions and grants no frame publication before Ready.
An unfinished parent hash keeps its open file and digest cursor across
an owner deadline before accept. It is discarded when complete. The
worker independently hashes the selected path before Ready.

## Native invocation and borrowed images

The same native instance, current image borrow, parameters and resource bank own
the complete call. UserEdited notifications may legally read current Source;
there is no universally pixel-free metadata preflight. Prepare that prerequisite
through the original graph, without dummy images or a second planning instance.

After parameter/clip preferences and before RoD/DSP, a temporal instance queries
[GetFramesNeeded](https://openfx.readthedocs.io/en/main/Reference/ofxImageEffectActions.html#c.kOfxImageEffectActionGetFramesNeeded).
HostSupport initializes each input to `[time,time]`, preserves discontinuous
ranges and explicit empty input sets, uses defaults on ReplyDefault despite
residual writes, and atomically rejects malformed/nonfinite/reversed/excessive
requests. Range metadata and temporal Clip/service admission are checked before
DSP. Actual pixels use the invocation-borrowed source resolver on demand; do not
enumerate continuous ranges into invented sample points or collapse range hulls.

Filter Source temporal access requires the effect and Clip declarations. Output
images remain current-time. Current Source Identity retains its exact copy
optimization. A legal temporal Source Identity uses normal Render and the original
input service. Temporal Output and Generator processing remain unsupported.

Input RoI admission precedes BeginSequenceRender. A refused RoI exits before
any render-sequence action and retains its original failure and diagnostic.
An accepted Begin brackets the Render attempt and its End, including Render
failure. The native SessionProbe covers all three failure stages and recovery
from a persistent message after a completed frame on Windows and Ubuntu.

The resident worker accepts an explicit noninteractive native frame range with
unit steps. It issues one Begin after preflight and one End after the last
Render, retaining the same native instance between frames. Graceful native
retirement ends an open range. Windows and Ubuntu ran a Required Sequential
SessionProbe with four accumulated Float32 images, rejection of a missing first
frame and a gap, exact End counts, and a fresh restart.

Selected Describe retains the declared frame order. Required complete-image
effects bind to the existing stateful execution contract. Before encoding,
Export checks the current samples of its prepared visual closure against each
occurrence's inclusive native range from the prepared Clip. For a nested
Sequence, the original parent Clip path identifies the execution instance
across frames. The cursor and resource bank both use that path with the
authored Effect identity. Clip-local sample time can advance without changing
the owner. History and processor-input fetches have separate admission and
cannot advance the ordered cursor. A partial range, repeated or skipped native
frame, or off-grid sample fails admission.

The original processor bank reserves the same instance between calls and
includes its retained bytes in the working set. An incompatible preparation or
interrupted attempt retires the range. A retry starts a new instance at the
first frame. Publication requires actual completion of every admitted range.
Single-frame and borrowed historical input paths require their own admission.

On Windows and Ubuntu, the native SessionProbe passed public Catalog install,
Clip authoring and two four-frame Float32 EXR exports. Each frame matched its
accumulated pixel reference. A truncated selection and repeated or skipped
native samples were rejected without publication. The unmodified SDK Retimer
also passed the public Float32 EXR regression on both hosts, along with the
ordinary Effects, Renderer and Export suites.

The native worker also accepts an explicit interactive mode. In this mode
each requested sample has its own Begin/Render/End bracket, with sequential
status clear and interactive render status set. These render-action flags
leave the existing editor and Question admission in control of the actual
editor. The preparation packet fixes the worker's mode for its lifetime.

Root Timeline pointer scrubbing may request this approximation through the
original Float32 CPU compositor. The Viewer publishes it with degraded
presentation quality and a transient attempt key. Repainting may reuse the
same attempt, and the persistent render cache receives no submission.
Releasing the pointer at the same coordinate invalidates the approximation.
A legal interactive Render refusal retires that instance while keeping the
effect available to future requests.

For a nested pointer drag, every parent binding must select its current
sample. Repaint retains the attempt and pointer release invalidates it.

Settled Preview captures the root Sequence range and pins its visual Programs.
Its existing Visual worker preflights coverage under the same occurrence and
placement scopes as Export, then streams the CPU composite one frame at a time.
The attempt selects original media and owns a working-frame lease for the
requested result. Publication waits for the complete ordered range and still
requires the original Preview generation. Pointer drag retains its separate
interactive behavior.

Constrain preflight to the root interval index while retaining nested and
transition dependencies. Apply the graph to source pixels before resizing
for the output canvas.

The immediate forward Playback successor uses the existing offscreen Viewer
slot. An exact current request retains an admitted ordered render across the
clock boundary, with its original cancellation and work deadline; only the
current presentation ticket can present it.

Ordered image history belongs to the existing continuity plan. Preflight
selects ordered ancestors of direct temporal inputs. A historical input uses
only completed outputs in the same occurrence, placement and sampling
profile. A read cannot advance the cursor or invoke that ordered processor.
Retained rasters count against the working grant, and missing history fails
explicitly. Finish, abort and generation invalidation release the backing.

Move a uniquely owned Float32 tile into its packed image only after checking
the ROI, sampling and representation. Fingerprint metadata and canonical
little-endian Float32 samples with cancellation checks between batches.

Export can reuse a budgeted converted CPU picture only after fresh media
selection. Match the weak allocation token, decoded contract, revision,
stream, geometry, sampling, alpha and color intent. Reuse of physical pixels
does not merge fractional graph evaluations. Fall back to fresh conversion
for oversized images or a zero-byte cache policy.

Both Preview and Export use the same per-occurrence cursor. A temporal input
read of an admitted sample at or beyond that cursor reports the requested
frame and the next upstream frame to render. A completed sample that is no
longer retained has a separate diagnostic. Supporting forward reads requires
the shared graph to advance the upstream occurrence before entering the
dependent Render action, with the same placement scope and working grant.

Every instance action narrows the borrowed image permission. Recursive
RoD/preferences/FramesNeeded actions cannot inherit UserEdited image access;
suspended caller handles survive until release at the caller's own action
boundary. Atomic permission reads cover joined plugin workers within a serialized
invocation. Overlapping independent actions/render threads are not qualified.

IPC17 keeps dependency exchange inside that active native call. Foreign threads
send bounded POD requests through the original child pump. Only its original
mutable RenderOwner evaluates upstream graphs, observes stop and grants memory;
no decoder, parent FnMut or graph closure executes on a plugin thread. Match
owner/serial/service/time to the single outstanding request. Exact-time misses
coalesce in one invocation arena; new immutable mappings append without rebinding
leased addresses. Arena backing outlives actions and error teardown. FrameBorrow
retires all source/provider addresses; image identifiers change on rebinding even
when time and storage slots repeat.

At most 256 additional images and 128 MiB aggregate payload are admitted. Frame
views validate time, bounds, stride, disjoint ranges, file length, matching
alpha/PAR and finite pixels; publication validation polls original cancellation
in 64 KiB chunks. Files are read-only in the child; JSON contains neither pixels
nor process pointers. Known map/path/descriptor storage is charged. Coverage
alpha remains in [0,1], Float alpha may be finite signed/out-of-range, and Opaque
requires one; lossless native association lowering does not clamp pixels. Native
requests stay in the declared author range. Unique graph tiles transfer pixels;
shared tiles refuse an unadmitted clone. Pre-submit refusal releases file slots.
After submission, a matching terminal releases its Source loans. A stopped
invocation also discards the output target without publishing pixels or feedback.
Missing or mismatched terminals retain the backing until process settlement.

Outside the connected input's declared temporal range, this host already has
NoImage semantics. Its spatial support is therefore known to be empty: answer
the [Source RoD query](https://openfx.readthedocs.io/en/main/Reference/suites/ofxImageEffectSuiteReference.html)
with an empty rectangle without acquiring pixels or clamping time. Unknown
in-range dependencies, invalid time and memory failures retain their errors.
This separates proven absence from inability to determine a region. No input
time-domain, Image fetch, execution service or wire contract changes.

## Preview, Export and cache ownership

`PreparedVisualProgram` borrows the original placement, Frame Execution Request
and source resolver. Media retime/interpretation, nested Sequence color semantics
and Solid input use the existing mapper. Historical Title/Adjustment and some
nested/stack/transition variants refuse explicitly. The Clip service's current
format is SceneLinear Float32 StraightCoverage; other formats require their own
admission, independently of the native association lowering above.

Frame Store admission attaches the complete originating media key to its decoded
allocation. Retarget only the source sample: file/stream fingerprint, proxy, RAW,
field, alpha and input color remain frozen. Never reopen current asset settings
to satisfy an older program. Both serial CPU domains use their existing result
channels, media scheduler and Frame Store, with one wait per domain and at most
256 distinct source keys per batch. Live processors wait under original Control
without DSP replay. Retirement/shutdown cancels domains before dropping replies
and partial leases, so decoder joins cannot wait on frames retained by this queue.

The original bounded EvaluationWorkingSet owns Sources and Executing phases.
Canonical program/placement/request and partial exact Ready leases survive
admission retries and producer wakes in its existing four physical slots;
speculative preparations evict first. Degraded media is queried again for quality
upgrade. Active grant replacement retires partial preparation; optional cache
trims do not replace that authority. Title pixels charge active CPU grants;
media leases remain charged by Frame Store. Resume only before DSP; unexpected
Pending after execution begins fails closed instead of replaying processors.

Source-ready temporal/nested CPU closures execute on the existing visual
Broker/worker and compositor bank; UI materialization must not block on late
media. Worker/results hold weak admission interest. Retirement cancels the exact
Broker binding without a payload cycle or parent-generation cancellation, blocks
publication and prunes failed observations. Failure consumption removes its
per-attempt failure key. Raw keys use the frozen program,
evaluation and raster, never reconstructed processed output. Only current work
can publish Viewer feedback. Original blocked, failure, stop and deadline
dispositions survive the handoff. Root per-layer GPU lowering remains intact.

Export uses its existing job Session and original execution request through CPU
and heterogeneous-prefix lowering. GPU continuation observes original job
cancellation; lowering cannot change time, intent, settings or observation owner.
Planned/late media share immutable decode-request lowering and read the existing
cache without storing extra history. Working conversion uses the decoded
allocation's already charged OnceLock and a temporary uncached color Session,
without reborrowing the active compositor's color Session or adding a bank/cache.
Preflight charges retained coverage plus conservative decode/alpha/color peak
(four Float32 RGBA buffers per source pixel); SDK/decoder heaps and RSS are outside
that logical reservation.

Lending dynamic input disables both lookup and publication of input-only output
caches. Installed OFX propagates Uncacheable through Preview, nested and persistent
consumers. Complete dependency identity is required before future cross-call
native caching. Missing media, unprepared input and RetryAdmission stay distinct;
typed upstream failure retires the waiting owner without quarantining its
definition or substituting the current image.

A prepared complete-CPU route is binding for Viewer media, including transition
inputs. GPU lowering must return the existing EffectRequiresCpu disposition before
demanding a heterogeneous working payload. The original CPU task then owns color
conversion, processor input service and the later GPU continuation.

Source reply liveness belongs to the active wait and its generation/epoch, not the
current UI feedback scope. A newer feedback view cannot revoke an executing
worker's admitted dependencies. Output/feedback publication keeps its exact
attempt checks. Seven real-media source controls retain the original cancellation,
deadline, shutdown, pixel and no-DSP-replay assertions and add scalar/Broker
feedback-view turnover. These use an owned processor, not a third-party plugin.

The CPU invocation inherits the earliest original media-work, cancellation and
observation deadline through the existing Control and execution authority. An
expired Source reply cannot become a persistent plugin/semantic failure. Preserve
the Control's typed stop reason; only a successful completion is additionally
checked against the original deadline at the producer publication boundary.
Release request-owned Sources and reservations before sending that terminal.

A stopped terminal carries the original attempt, generation/epoch/output and
Current demand identity. Only the exact active attempt may retire pending work;
an original deadline may propose Late for its matching demand. Playback alone
consumes that candidate, including its demand sequence. Child expiry neither
cancels the generation nor publishes pixels, failure memory or success cache.
Explicit generation cancellation keeps the existing retirement path.
After accepting a different frame in the same Preview execution scope, the
scheduler may stop the old attempt as replaced. Only a resumable independent
startup may stay in its original bank entry. Generation changes release
pending preparation. A replaced attempt has no presentation authority.

## Qualification and remaining work

Exercise ordered and interactive requests separately. Verify backward seek,
fractional input, overlapping nested placements, interrupted work, budget
refusal and pixel equality with Export. For the measured full-resolution
limits see [native plugin qualification](../dev/native-plugin-compatibility.md).
