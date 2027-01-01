# Playback Engine

Native decoded-output release can wake the existing Frame Work Broker lifecycle
transport through a weak waker. The notification retains no Broker or queued
payload and carries no completion authority. Workers still inspect their native
leases and destroy their own obsolete decoder Sessions before reporting closure.
Cross-family admission remains blocked while any worker has deferred native
retirement. The last-output wake lets that worker consume the old Session and
only then acknowledge the existing residency revision; a wake alone never
permits the new family to allocate overlapping decoder pools.

Preview distinguishes CPU RGB consumers from CPU field processing whose output
can remain compact YUV. BWDIF still belongs to the existing decode Session and
runs before scaling/color/composition; its CPU requirement excludes native GPU
surfaces without forcing RGB expansion. The canonical representation selector
uses the existing compact CPU YUV representation only for proved supported opaque
encoded layouts. CPU working/data consumers retain RGB, and required GPU
residency still fails when field processing needs CPU access.

At natural Ended, Preview may consume an already completed exact successor before
retiring transport work. The existing execution owner checks its generation and
full epoch/frame/quality intent; App additionally verifies unchanged authoring,
output extent and display contract after external dependency refresh. Promotion
then crosses normal generation binding and exact output-key reuse, preserving
the original already-visible flag and current presentation ticket. No decoder
inputs are retained and seek/device/authoring changes cannot use this path.
Headless terminal cleanup retains an exact prepared-current physical output until
normal promotion; only unrelated terminal preparation is discarded to release
presentation capacity.

The existing evaluation working set retains at most one resource-free completion
proof after releasing the physically completed evaluation. It contains the exact
picture key, compiled output identity, resolved presentation quality and typed
media dependencies, with no decoded frames or GPU resources. A stopped request
may use it only for the identical picture contract, then recomputes the monitor
and scope overlays and asks the existing output owner for exact-key reuse. Media
dependency invalidation and full working-set clear remove this proof. Transient
plans never produce one.

Transport work retirement cancels the old generation and prepared successors while
retaining the independently owned final Viewer output as stale. Only a newly
resolved exact output key can make it current through the existing execution
coordinator. Authoring-session, device and shutdown invalidation still discard
that output. This distinction does not retain decoded native surfaces or relax
presentation generation checks.

Headless candidate wall time includes presentation arbitration and the following
resource-policy projection. Slow-boundary diagnostics attribute these separately
from applying the Viewer GPU grant, with the observed frame attached. These are
measurements only: they neither advance the clock nor alter presentation deadlines
or qualification outcomes. A slow candidate is not, by itself, proof of slow GPU
recording or decoding.

After an Adapter proves exact physical GPU completion and finalizes Presented/NoDemand, `release_completed_gpu_evaluation(output_key, playback_intent)` may retire that evaluation's reuse owner, including native decoded inputs. The bounded evaluation set records the final monitor/scopes key together with epoch, frame and quality; equal pixels at a different transport intent cannot retire a successor. Pending evaluations and Frame Store entries are untouched. In-flight candidate clones retain their independent CPU/native leases. Native decoder-family shutdown remains separate from dropping this optional reuse reference. This lets ordinary cache pressure reclaim old inputs after completed GPU output has become authoritative, without increasing the optional cache budget or granting speculative work Current capacity.

Both immediate successor and farther lookahead requests are speculative media work. The shared media Adapter projects both ticketless purposes to Prefetch, never Current, including cache hits: they retain their physical payload lease without acquiring Current working-set protection. Optional capacity refusal therefore cannot reclaim an earlier Prefetch under a falsely promoted Current role. Physical immediate-successor GPU ownership remains a separate exact-intent contract. Renderer transfer prewarming is also speculative: Window and Headless
use the same bounded prewarm seam, which cannot replace the currently admitted
Viewer candidate's physical input set. Complete current preparation and recording
share the Renderer resource admission and upload owner; Playback does not infer
transfer readiness from individually sampled inputs or acquire another queue.

The shared CPU staging owner exposes borrowed frames in the existing transport
intent horizon's next-use order. Both Window and Headless project that order to
the renderer's bounded physical upload horizon on each maintenance turn, even
when no new CPU frame is staged. This replenishes uploads as prior inputs are
consumed without repeating semantic evaluation. The renderer keeps at most four
distinct speculative physical inputs; the farther CPU horizon remains intact.
No renderer Timeline ordering, additional Playback state or enlarged budget is
introduced by this projection.

A CPU-complete speculative GPU frame may acquire the current Frame Presentation
Ticket only after the Preview Runtime resolves the current snapshot through the
same `ViewerPreviewGenerationKey` construction used by ordinary production.
The open Authoring Session, Project/Sequence revisions, playback epoch, output
extent, display-output identity, and resolved monitor color space must still
match the generation that prepared the frame. A changed Viewer display policy
therefore rejects the staged artifact before synchronizing the current demand;
the ordinary production path then rotates the sole Preview generation and
rebuilds monitor adaptation from the new contract.

Priming also proves the next distinct physical source inside the bounded cold-open horizon before it releases the clock anchor. The shared preroll seam may overlap that future decode with GPU presentation only after the complete current-frame media closure is physically resident; a partial multi-input closure retains absolute admission priority. Distinct-source discovery uses the renderer's canonical inclusive range closure and a monotonic prefix binary search for the first Asset outside the current media set. The App then lowers and validates the exact returned frame before admission. The visible current owner admits the activation against the original preroll deadline and reports its residency as a separate Playback observation; the deadline is never renewed. Once Playing begins, current turns only replenish the same bounded window, while speculative successor and farther-lookahead turns cannot recursively scan it.

A successfully retained Playback Prefetch completion in an active Playback transport requests one current-candidate retry even when no evaluation is waiting on that producer. The existing media retry owner retains that request across polls until an ordinary current evaluation acknowledges it; ticketless successor and lookahead evaluations cannot consume it. A Ready current binding still consumes this completion notification: the exact retained picture remains Current while its ordinary media planner replenishes the future window under the same physical reservation and Frame Store grants. Headless resolves this request through the same Preview current-candidate entry and its existing Current presentation branch; a physical already-visible shortcut cannot bypass that planner or consume the notification on its behalf. Waiting for another picture boundary would leave a multi-layer window permanently one frame ahead and postpone a shared-worker cold source until its decode can no longer fit before the cut. After acknowledgement an empty completion poll creates no retry; neither the notification nor the refill creates a Frame Delivery, changes Clock Master, or renews a deadline. Background completion without an active Playback transport cannot retain a future-window retry.

The Window Adapter also treats a ticketless exact-current GPU candidate as an observation only when the same physical texture is already Ready and no pending Frame Demand exists. It performs no visibility commit, creates no Frame Delivery, and does not schedule another repaint. A stale slot, distinct texture, or replacement demand still requires the ordinary presentation authority.

When a distinct cold source shares a near Playback worker and has finite observed preparation coverage, the scheduler first protects the immediate complete picture, then replenishes that worker's bounded source inputs. Other-worker distant holes cannot spend the cold source's physical reservation before its coverage settles. After the cold attempt owns its real Broker reservation and coverage guards, the independent worker may fill the first missing complete picture with the remaining grant. This ordering lets repeated completion polls converge at an unchanged Timeline coordinate without increasing capacity, changing quality, or claiming distant cache residency as presentation.

Cold-activation GPU-object preparation has its own ticketless execution purpose. Its resolved evaluation lives only for that prewarm call and does not enter the ordinary four-entry evaluation LRU; dropping the frame releases its transient media protection after renderer backend objects are ready. This keeps the far activation coordinate outside the ordinary realtime evaluation set while the bounded staging owners protect the near horizon. The cold frame still uses the same Timeline resolver, exact media keys, GPU input preparation, deadlines, and cancellation policy.

A far activation may also reuse a physical source that still contributes to
the near pictures, including a repeated clip that restarts its source sample.
Decoding that input changes the same worker-local cursor. Before admitting it
out of presentation order, the scheduler proves residency of every intervening
required sample from that source inside the existing temporal and physical
budgets. Pending work is not residency. Those sample guards survive decoder
completion and activation readiness until the cut or ordinary identity/resource
invalidation. Independently covered distinct sources may still prepare while
the shared cursor waits; no second decoder or Playback authority is created.

The configured media-resident Priming prefix is at most six future frames, covering the complete 250ms temporal window at the canonical 24fps qualification rate. Physical frame planning reduces that near prefix when the current frame plus a complete multi-layer cold-source activation would exceed the Standard eight-surface grant; no ninth speculative surface is admitted and no partial frame closure is counted preservable. Exact Current work reuses its already-resident prefix entry, and rolling eviction releases past coordinates before admitting farther work. Playing keeps the rate-derived 250ms temporal window, with at most two queued or in-flight prefetch decodes.

Priming may overlap the farther cold-source batch with current decode only after
every dependency of the exact current picture already has Broker reservation or
Frame Store residency. The cold batch receives its atomic physical leases next;
ordinary immediate and rolling repair remain closed until current residency is
complete. This opens independent decoder sessions in parallel without allowing
speculation to precede, partially own, or evict the visible current closure.

Current picture materialization admits all exact media requests from the renderer's already validated visual closure before returning a Pending dependency. Requests are deduplicated by complete source sample, input color, picture interpretation, extent, and CPU-working requirement; Ready results retain their protection leases for the bounded evaluation. The executor consumes this batch without re-querying author state or granting presentation readiness to an incomplete frame. This keeps a static overlay from postponing the first admission of a video's other Current inputs.

The evaluation coordinator observes the complete `MediaPreviewKey` chosen by the media Adapter for every request in that admitted closure and stores those keys on both retained producer waits and Ready evaluations. Completion, cancellation, and settled-owner recovery invalidate only entries that name the exact key. A prefetch for another source sample of the same Asset therefore cannot discard an already staged current or successor evaluation. The key includes frozen source identity, sample target, representation, source color, picture geometry, alpha interpretation, and renderer preparation intent, so proxy or hardware-path changes also stay isolated.

Media work leases expose their immutable physical admission class to completion
adapters. This is evidence of the grant actually owned by an execution, not a
new scheduling authority. Optional cache retirement can therefore be separated
from failure of a Current working-set grant without changing either capacity.

## Purpose

The Playback Engine owns realtime transport semantics. It converts commands,
monotonic time, clock observations, audio health, and Frame Deliveries into one
authoritative Playback Snapshot plus bounded work directives. UI, Viewer,
decode, renderer, and audio adapters execute directives; none of them may
independently advance, pause, buffer, or end transport.

This is the production boundary. `AppState`, application playback modules, and
Window/Headless UI code adapt commands, observations, media execution, and
presentation around the shared Engine and Preview Production Runtime; none
retains independent transport authority.

## Goals

- Audio-master realtime playback with deadline-based video dropping.
- Synthetic monotonic time when an audio device is unavailable.
- Short, bounded priming after play, seek, device recovery, and disruptive
  quality changes; no per-frame stop/start clock behavior.
- Latest-epoch cancellation and stale-result rejection.
- Explicit degraded and blocked outcomes; no silent proxy or color changes.
- Headless deterministic tests using fake clocks and executors.
- Exact signed rational phase rates, editorial J/K/L shuttle semantics, and
  direction-correct demand/deadline/prefetch behavior.

## Excluded capabilities

- Variable-rate/reverse audio, pitch correction, optical flow, or frame blending.
- Automatic proxy selection or persistent project-setting mutation.
- Cross-process playback workers.
- A public cross-platform decoder trait before two production adapters require
  a real seam.

## Ownership

| Module | Owns | Must not own |
| --- | --- | --- |
| Playback Engine | session epoch, transport state, timeline anchor, rate/direction, Clock Master selection, priming/recovery, deadlines, drop decisions | decode sessions, GPU resources, audio callback buffers, UI state |
| Audio Playback Engine | device/stream lifecycle, rendered PCM queue, consumed-sample observation, preroll, underrun/device evidence | timeline transport decisions |
| Frame Work Broker | bounded semantic admission, queued transport, worker-lane-bound execution leases, latest generation, current/prefetch priority, still preemption, lowered deadlines, first-close timestamp, completion stamps, cancellation, freshness, and class/priority/lane evidence | codec payload interpretation, Clock Master or transport state |
| Monotonic Runtime Clock | process-local lifecycle-age, expiration, and evidence timestamp sampling | Playback Session advancement, authored/media time, wall-clock identity |
| Frame Cancellation Evidence | exact all-run cause/timing aggregates and the shared cancellation acceptance policy | cancellation authority, codec checkpoints, UI presentation |
| Preview Frame Store | physical decoded-media allocation ledger, optional decoded/final-raster residency, exact-current demand protection, current/stale Viewer pin, count/byte/native-resource grants, failure memory | request priority, pending/in-flight scheduling, deadline policy, proxy selection, media/color interpretation, Widget payloads |
| Playback Preview Pump | one pending-demand sample, ordered completion/expiration delivery application, exact-current-demand video-preroll observation, Window/Headless-neutral pump outcome | decode/render implementation, Widget refresh, GPU resources |

The pump outcome also carries the one exact terminal candidate accepted during
that turn. Headless execution retains this receipt through candidate/GPU
reconciliation. An output that completes after Playback accepted `Late`,
`Blocked`, `Canceled`, or `Failed` cannot overwrite the terminal opportunity as
`Ready`; the receipt remains bound to its epoch, quality revision, and frame. Acceptance is retained separately from public `PlaybackSnapshot` mutation: consuming a recovery demand can leave transport state, coordinate, and quality unchanged while still exhausting that exact terminal authority.

The Headless clock-boundary pump samples its demand identity before applying
deliveries: a terminal result can itself change the quality revision and leave
no pending demand. Matching against the resulting snapshot would discard the
accepted terminal fact and strand the next pre-clock opportunity in Loading.
The retained terminal status enters the existing bounded recovery path; neither
identity validation nor its deadline is relaxed.

| Preview Execution Coordinator | complete generation binding, pending state, executed presentation quality, candidate identity, exact registered output | timeline interpretation, codec payloads, GPU resources, Widget state |
| Preview Output Unavailability | `NoContent`/`Blocked`/`Failed` disposition, owning production stage, stable code, bounded aggregate evidence | scheduler policy, renderer error details, localized UI wording |
| Presentation Adapter | output registration, Viewer handoff, exact presentation-ticket completion, presentation evidence | timeline advancement, GPU color/composite interpretation, scheduler state |
| Playback Evidence | immutable events, aggregates, reports | policy decisions |

`AppState` owns the Playback Engine as project runtime state. It exposes a
snapshot to UI models but does not mirror individual playback booleans.

### Crate placement

The pure state machine lives in the `mondrian-playback` engine crate. It
may depend on `mondrian-core` time/ID/value types, but not on winit, widgets,
wgpu, FFmpeg, CPAL, platform code, `AssetLibrary`, or concrete `Sequence`
internals. App code lowers the active sequence into an immutable playback
timeline descriptor and supplies observations through the Interface.

Media/audio/render implementations remain in their owner crates and enter as
app-level adapters. This direction prevents `mondrian-media` from becoming a
second editor-state owner and prevents the pure Engine from accumulating codec
or UI conditionals. Its public Interface remains limited to transport commands,
observations, snapshots, Frame Demands/Deliveries, presentation tickets,
semantic scheduling classes, and bounded scheduling evidence. Concrete media
keys remain opaque generic Adapter values.

## Runtime flow

```text
TransportCommand ─┐
MonotonicTick ─────┼──> Playback Engine ──> FrameDemand ──> Frame Work Broker
AudioObservation ──┤          │                                  │
FrameDelivery ─────┘          ├──> AudioDirective ──> Audio Engine
                              ├──> PlaybackSnapshot ──> UI
                              └──> PlaybackEvent ──> Evidence

Frame Work Broker ──> media decode ──> render/presentation ──> FrameDelivery
Audio Engine ──> device callback / synthetic availability ──> AudioObservation
```

Each Audio Playback render generation is carried across the PCM Adapter Seam.
Exactly its first admitted window is `Enter(generation)`; every later window is
`Continue(generation)`. Queue admission flips this state only after the Enter
work item is accepted, and reprime always installs a fresh pending Enter. The
Timeline PCM Adapter maps the generation to the audio Runtime continuity epoch
and validates exact next-sample progression. A changed coordinate can never be
treated as an implicit seek/reset.

The same request carries one device-facing semantic `AudioChannelLayout`. The
Timeline PCM Adapter prepares the root Program in the active Sequence's authored
layout, then applies a separate prepared delivery matrix into the requested
device layout. Each decoded source retains its own native layout and crosses its
Component matrix before Sequence processing. Every boundary validates complete
layout identity rather than channel count; an unsupported source/Sequence or
Sequence/device pair invalidates preparation instead of invoking a platform
default downmix.

The Runtime propagates that discontinuity into independent nested-instance
state domains. Child entry is lazy because the parent time map, not the root
sample coordinate, determines the first child sample. Nondecreasing child
demands replay skipped history exactly; generic stateful reverse mapping is
rejected before playback until an explicit reverse/checkpoint/materialization
capability exists. Playback never guesses child coordinates or resets child
state on an ordinary cache miss.

The PCM Adapter also declares whether windows are independent or mutate
generation-owned history. Independent-window failures preserve media duration
with exact silence and evidence. A stateful failure, including an invalid PCM
contract after execution, poisons all later work: Audio Playback cancels and
clears the old generation, captures its final output evidence, begins recovery
preroll at the authoritative Playback position, and admits only a fresh
`Enter`. The application submits the captured final device observation before
using Synthetic Clock Master during recovery. Repeated poisoned generations
consume a fixed recovery budget; exhaustion becomes `RenderBlocked` with no
further scheduling. Explicit reprime/source binding/device open starts a new
attempt cycle, while a generation that completes preroll clears the streak.

The main event thread calls the Playback Engine. Decode/render/audio workers do
not mutate it; they return observations tagged with the session epoch.

## Core model

Concrete Rust names may evolve, but the semantic Interface is fixed by this
document.

### Playback Session

A session contains:

- monotonically increasing `epoch`;
- active `sequence_id` and immutable timeline revision/signature;
- exact grid-aligned anchor in the active Sequence domain, currently stored as
  a validated `FramePosition` whose time base is fixed by the immutable
  Timeline binding and exactly projects to `TimelineTime`;
- signed rational rate and direction;
- Playback Quality Policy revision;
- Clock Master and clock-handoff state;
- Transport State;
- presentation sequence number and last accepted delivery;
- accumulated evidence counters.

Play after stop/end, seek, sequence/project switch, rate/direction change,
proxy/original change, or timeline semantic revision starts a new epoch. A
temporary resolution-scale change may remain in the same epoch but increments
the quality-policy revision, invalidating incompatible demands.

When Clock Master advancement replaces a timed current demand before that demand
has any accepted terminal delivery, the Engine records one missed-presentation
pressure observation before issuing the replacement. This is not a synthetic
Frame Delivery and does not let video stall or rewrite Clock Master time. It
only feeds the same bounded resolution-recovery policy as late or failed
deliveries, so a decoder that never completes inside presentation cadence can
still enter `Half` and `Quarter` recovery instead of remaining indefinitely at
`Full`.

### Commands

- `Play`, `Pause`, `Stop`
- `Seek { position, interaction }`
- `Step { frames }`
- `SetLoopRange`, `ClearLoopRange`
- `Shuttle { Forward | Reverse }`: a stopped/opposite-direction command starts
  at signed 1x; repeated same-direction commands double 1/2/4/8/16/32x.
- `SetQualityPolicy`
- `ProjectChanged` / `TimelineRevisionChanged`

Commands are synchronous state transitions. They may emit directives but must
not decode, render, block on a device, or wait for a worker.

`K` is Pause, never a synthetic zero rate. Only exact forward 1x may use Audio
Device Clock Master or consume ordinary realtime audio; reverse and non-1x
transport explicitly mute/idle that path and remain Synthetic-clocked. Signed
phase multiplication rounds elapsed magnitude toward zero before applying
direction, so fractional forward and reverse rates cross mirrored boundaries
under one rule. A shuttle transition preserves the current subframe phase,
rotates Epoch, primes the direction-correct current demand, and never reanchors
through an integer-frame approximation.

An App Adapter applies Sequence identity, persisted monotonic
`SequenceRevision`, evaluation time
base, content end, and the requested position as one validated
`PlaybackTimelineBinding`. `play_timeline` and `seek_timeline` commit that
binding and the transport transition atomically. One user Play or Seek intent
rotates exactly one epoch: the Adapter must not compose a public timeline reset,
seek, and play sequence. A seek received during Priming, Playing, or Recovering
preserves play intent and publishes the new bounded Priming demand immediately;
a paused or stopped seek publishes one untimed demand. Pausing an active
transport also atomically supersedes its current deadline-bound demand with an
untimed demand for the authoritative pause position, so a delayed still-frame
presentation cannot be misclassified against the obsolete realtime deadline.
Binding and position time bases must match or the complete transition fails
without partial mutation.
The external Timeline Seek Product payload retains its complete
`FramePosition`; `app::playback` owns the sole Product-to-Playback Adapter. It
converts the input grid to exact nonnegative `TimelineTime`, lowers once onto
the bound Sequence grid, and only then calls the atomic timeline seek Interface.
UI, panels, scripting, and Headless callers do not pre-discard the input time
base or compose reset and seek transitions themselves.
Every public transport operation returns a typed result; dispatch through the
ordinary `Action` envelope and the closed `TimelineProductAction` algebra
preserves that result. Before publishing a new Engine snapshot, the App Adapter
must finish every fallible Sequence binding, duration, audio-program
preparation, and exact audio-anchor validation. The Engine itself evaluates a
candidate Session and installs it only after all checked phase, deadline,
Epoch, and demand-identity arithmetic succeeds. A rejected Play, Pause, Stop,
or Seek therefore cannot report success, rotate transport identity, change the
audio generation, or update UI transport state. Authoring commands that require
transport to stop perform that fallible stop before their author transaction;
runtime reconciliation after an already committed author transaction is
explicitly best-effort and may never relabel the author commit as failed.
The project document's successful-save revision is not accepted as this value:
draft edits, failed saves, Undo, and Redo must still rotate semantic identity.

### Observations

- monotonic tick with a nondecreasing timestamp;
- audio device state and consumed-sample position;
- audio buffer depth, underrun, and preroll readiness;
- terminal Frame Delivery;
- worker/capacity health required for recovery decisions.

Observations with an old epoch or policy revision are recorded as stale and
cannot alter the current session.

The Engine's accepted-observation timestamp is the sole monotonic high-water
mark for Playback execution. App process-monotonic projection, audio snapshots,
presentation completion, preroll, and Evidence all read or advance that one
value; Evidence is never a secondary clock authority. An Adapter must validate
epoch, generation, or demand identity before the Engine accepts its timestamp,
so rejected stale work cannot advance time. After an accepted observation the
App reanchors its one observation-instant-to-Playback projection when that
observation establishes a transport clock anchor. There is no second App
timestamp accumulator. A later event-loop tick maps its absolute instant from
the new anchor, so time before an intervening Viewer, audio, or preroll
observation cannot be counted again.

## Transport state machine

```text
Stopped ──Play──> Priming ──minimum readiness──> Playing ──Pause──> Paused
   ▲                │                              │  │              │
   │                ├──fatal blocker──> Blocked    │  └──end──> Ended
   │                └──cancel/Stop────> Stopped    │
   │                                               ├──pressure──> Recovering
   └──────────────────────Stop─────────────────────┴───────────────┘

Paused/Playing/Recovering/Ended ──Seek──> Priming
Blocked ──policy/source/device correction──> Priming
```

State definitions:

- `Stopped`: no running clock; transport position follows stop policy.
- `Paused`: stable position; exact still-frame work is allowed.
- `Priming`: clock is held at an anchor while minimum audio/video readiness is
  acquired within a bounded budget.
- `Playing`: Clock Master advances continuously; late video is dropped.
- `Recovering`: clock continues; speculative work is suppressed and temporary
  preview-resolution reduction may be applied.
- `Ended`: final content frame is stable; the next Play follows restart policy.
- `Blocked`: correctness or required capability prevents playback. It is not a
  synonym for slow decode.

UI may display “缓冲” for Priming, but internal code must not reuse one
`buffering: bool` for Priming, Late, Recovering, and Blocked.

## Clock architecture

### Clock Master kinds

1. `AudioDeviceClockMaster`: authoritative device-consumed sample position,
   not the number of samples queued or rendered.
2. `SyntheticClockMaster`: monotonic elapsed time anchored to exact timeline
   time and rational rate.

Displayed video frames are never a Clock Master. Presentation can be late,
dropped, occluded, or refresh-rate limited and therefore cannot define media
time.

### Audio clock observation quality

Callback activity alone is not automatically a hardware playback-head
measurement. Every Adapter therefore publishes cumulative callback-consumed
frames corrected by its output-playback delay and an explicit uncertainty.
When the Adapter supplies a timestamped playback delay, the App subtracts
callback age from that delay to project the consumed counter to the observation
instant. Projection stops at the submitted audio tail; age beyond that tail
contributes to uncertainty again. The delay and its local sampling instant
travel together through buffer filling and conversion so execution time remains
part of callback age instead of silently moving the estimate's origin.

The native Windows shared-mode path queries `IAudioClock::GetPosition` on the
single COM stream worker immediately before each packet submission. It measures
the submitted tail against that device position, uses the correlated 100 ns QPC
sample to project the position to the local observation instant, and caps that
projection at the submitted tail. `IAudioClock::GetFrequency` is a fixed nominal
frequency and does not include device drift relative to QPC, so adjacent
correlated samples measure their device-time versus QPC-time residual. The path
publishes that residual, query duration, and one device-frame quantization as
uncertainty. Portable CPAL backends use
the host playback timestamp and retain one complete callback span as their
uncertainty floor; without a host delay, the bound retains the larger of
callback age and callback span. Both currently retain the conservative
`CallbackConsumptionEstimate` grade. Mondrian must not relabel either as an
exact hardware position until the public contract distinguishes a
stream-correlated native device-clock grade and validates that contract on each
backend.

Availability is independent of observation grade:

- `Running`: the observation is fresh, plausible, and inside its uncertainty
  policy;
- `Uncertain`: a previously healthy active stream has temporarily stopped
  producing fresh callback evidence, but has not reported loss or failure;
- `Unavailable`: no sufficiently monotonic or stream-correlated observation.

Every usable observation must carry stream generation, sample rate, an exact
`AudioSamplePosition` media anchor on that same rate, integer consumed frames,
observation timestamp, latency estimate, monotonicity status, and uncertainty.
Rate/anchor mismatch, a negative realtime anchor, or unrepresentable position
fails before Engine state changes. Reports preserve the grade. A callback
estimate may drive Alpha playback only when its uncertainty remains inside the
configured A/V budget; it
must never be reported as an exact hardware position. `Uncertain` preserves an
already-active Audio Device Clock Master for at most the versioned one-second
grace interval. The consumed-frame fact remains unchanged while the phase is
projected at nominal rate and its conservative uncertainty grows by callback
age. Fresh qualified evidence resumes the same interval; expiry selects
Synthetic Clock Master continuously.
`Unavailable` selects Synthetic Clock Master immediately because explicit
device loss/failure is not uncertainty.

Callback consumption is also bounded against monotonic time since the current
output activation. A backend or APO report that advances farther than elapsed
activation time plus the stale-callback and one-buffer tolerance is rejected as
`Unavailable`; it cannot jump timeline position and the Engine remains on the
Synthetic Clock Master until plausible device evidence returns.
Once Audio Device Master is active, its media anchor is immutable for that
consumption interval. The raw host callback counter is an exact monotonic fact;
a changed anchor or decreasing raw counter hands off continuously to Synthetic
Master before the new observation can move the timeline. The delay-corrected
device position is a point estimate inside the recorded uncertainty interval.
The exact counter/anchor checks precede the `Uncertain` grace branch; that branch
cannot hide a raw rollback or keep the old Audio authority across an unqualified
stream-generation replacement.
A refreshed callback must also preserve the continuous phase already extrapolated
from the previous observation. The Engine clamps an overlapping backward phase
estimate before replacing its audio anchor, includes the clamp displacement in
the retained uncertainty, and rejects a correction outside the original policy
bound. A snapshot-only frame clamp is insufficient: the next tick would otherwise
rewind. An impossibly slow refresh hands off to Synthetic without moving the
existing phase backward, just as an impossibly fast sample slope does.

Across a callback boundary that point may move slightly backward when the
counter and the host playback-delay estimate advance together. Adjacent
overlapping uncertainty intervals retain the last proven device position;
non-overlapping regressions or an advance faster than elapsed time plus both
endpoint uncertainties still hand off fail-closed. A reprime must therefore
pass the normal phase-aligned handoff gate instead of reusing callback
consumption accumulated against an old anchor.

WASAPI observations carry the signed difference between device position and
its correlated monotonic timestamp. The Engine compares the two observations
it actually received, which can span several device callbacks. A negative
correlation change contributes only to the regression bound. A positive change
contributes only to the advance bound. The existing uncertainty policy limits
either change. The per-observation error still covers query and sample
quantization, and portable outputs without correlated device positions use
their existing callback uncertainty. Native control holds use the same
comparison.

### Master selection

- A healthy audio stream with reliable consumed-sample evidence selects Audio
  Device Clock Master.
- A selected Program Output whose compiler-owned
  `AudioProgramExecutionDemand` is `ProvenSilent` uses Synthetic Clock Master
  directly rather than opening a meaningless silent device stream. Track
  presence or mute is never substituted for that evidence because a pre-mute
  send, Bus processor, tail, or generator may still require execution.
- Device open failure, loss, or an invalid sample position switches to
  Synthetic Clock Master immediately and without discontinuity. A merely stale
  callback first enters bounded `Uncertain`; only sustained uncertainty switches
  to Synthetic.
- An ordinary audio underrun does not instantly replace the master. It first
  enters audio recovery; repeated or unbounded invalidity triggers handoff.

### Handoff invariants

At handoff time `t`, old and new masters are mapped to the same timeline anchor.
The published timeline position must never move backward during forward `1x`
playback. Handoff emits old/new source, phase error, reason, and duration.

Synthetic → Audio requires:

1. device identity/config stable for a configured interval;
2. output stream running;
3. minimum PCM preroll queued;
4. at least one reliable consumed-sample observation;
5. absolute point phase error plus its uncertainty upper bound within the hard
   handoff budget.

Phase qualification compares the audio candidate with the continuous
Synthetic Clock position at the observation timestamp, not with the published
integer video-frame start. The latter is quantized by as much as one frame
(40 ms at 25 fps) and can falsely reject a correctly aligned audio stream when
the handoff budget is smaller. Published video position remains frame-based;
only the cross-clock qualification reference preserves subframe monotonic time.

Handoff preserves monotonic Timeline Time and records signed point error,
uncertainty, and their conservative sum. Sample-duration upper bounds use ceil
or an exact checked rational comparison; floor conversion may not admit a value
one nanosecond beyond policy.
An accepted error may remain within the versioned hard budget until a
separately specified bounded correction Adapter exists. Error outside that
budget keeps Synthetic Master active and reprimes audio. No path may jump
Timeline Time, duplicate or drop an arbitrary video interval, or claim
resampling/slew without an explicit ratio, duration, audibility, and evidence
contract.

### Event-loop clock boundary

The winit Adapter samples one absolute process-monotonic `Instant` on every
`AboutToWait` and forwards only that value. Window code owns no elapsed
accumulator, running-at-both-ends test, or Playback timestamp. `AppState` maps
the instant through its one checked observation projection, takes the maximum
with the Playback Engine's accepted high-water, ticks the Engine, and reanchors
the projection to the same instant and resulting high-water. Mapping fails
closed on a regressing instant or overflow. Saturating timestamp addition is
reserved for diagnostics or explicitly saturating budget aggregation; it
cannot create transport, deadline, or presentation authority.

Play, Pause, Stop, and Seek sample and reanchor this projection at their command
instant. Play/Resume therefore excludes preceding idle time; Pause/Stop/Seek
first account for the final running interval without relying on a later UI
tick. Audio-device observations remain authoritative after handoff, while the
same projection keeps the Synthetic Clock Master continuous during device
absence, preroll, and recovery.

Physical audio queue service and audio-clock observation are two explicit App
Adapter stages. Ordinary product pumping performs both in order. The Headless
AV coordinator may poll and refill the same concrete Audio Playback owner while
an exact current picture is still resolving. Before Audio Device handoff, that
operation fills PCM without publishing device-clock authority. After handoff,
it refreshes the live Audio Device observation, which may advance transport
past an unresolved picture. That expired picture is recorded as stale; its
deadline is neither renewed nor used to freeze the Audio Device clock. Device
lifecycle events are applied immediately in both cases.

### Time representation

- Authoritative Timeline anchors use ADR-0004 exact Timeline Time in the active
  Sequence domain. Frame and sample positions are explicit evaluation adapters.
- Monotonic duration is runtime-only and never persisted.
- Video scheduling resolves a Frame Position/evaluation instant; audio
  scheduling resolves an integer sample position carrying its sample rate.
- Realtime audio prepare/reprime asks the Engine to lower the authoritative
  phase at one explicit Playback Epoch and monotonic timestamp directly to an
  `AudioSamplePosition` using nearest-sample rounding. It never round-trips
  through the published integer video frame. While Audio Device is master, the
  requested sample rate must equal its active anchor rate.
- Conversion uses checked rational arithmetic at seams. Floating point may be
  used for filters/metrics but is not the authoritative accumulated position.

## Frame Demand

Each demand includes:

- session epoch and quality-policy revision;
- sequence/timeline revision;
- exact target Timeline Time plus the resolved video Frame Position and
  evaluation-grid contract;
- access intent (`PlaybackCursor`, `ScrubCursor`, `StillFrame`);
- optional presentation deadline and demand sequence number; paused seek
  demands are untimed and remain useful until superseded;
- requested output extent/temporary resolution scale;
- proxy/original selection fixed by user/project policy;
- source/color/display contract revision;
- stale-frame permission;
- cancellation token scoped to epoch/demand.

An epoch carries process-local transport identity and a transport-local
revision. Transactional Engine clones preserve their lineage; independently
created Program and Source transports cannot authorize each other's Frame
Deliveries or preparation, even at equal frame and revision coordinates.
The numeric revision is diagnostic; publication compares the full epoch.

The single Viewer selects the active transport slot. Program and Source retain
independent exact cursors and marks. Source is a transient Sequence projection
over the same project Asset Library, color resources and proxy policy. Only
the active Engine drives the shared Preview runtime and Audio Playback
renderer. Switching first quiesces the outgoing audio graph, then exchanges
the active and parked Engines. Program author transactions resolve their own
parked position while Source is active. Source scrub gestures retain an
exact origin for cancellation, coalesce interactive seeks and always settle
the final captured frame through the active demand authority.

The Engine emits demands based on clock position plus a bounded lookahead.
Priming owns its independent `priming_limit`. Once Running, the current Frame
Demand deadline is the earlier of (a) the target frame's next exact media-frame
boundary and (b) the last instant permitted by the product's conservative
video-presentation phase budget. The latter uses
`abs(clock_phase - target_pts) + clock_uncertainty`; between Audio Device
observations both extrapolated point phase and callback-age uncertainty grow,
while Synthetic Clock has zero uncertainty. A mid-frame or tardy host tick
therefore receives only the remaining proven budget, never `now + one frame`.
The App may cap a distant wake for responsiveness but must preserve zero and
sub-millisecond remaining durations exactly; rounding them up to a nominal UI
timer quantum would knowingly sleep past the Engine's phase deadline.
Reissuing the same target for a quality revision or Clock Master handoff may
conservatively retain an earlier deadline but can never renew it. Final
presentation classification revalidates an Audio Device ticket against the live
point phase plus uncertainty at physical commit; generic late grace cannot
authorize publication beyond the hard A/V phase budget. The same
pending deadline participates in the Engine's next-wake result, so a scheduler
cannot sleep until the successor frame boundary after phase authority has
expired without first observing that deadline. A clock tick records that
observation for the exact demand identity. An unavailable result then waits on
its producer notification or the ordinary Clock wake instead of rescheduling
the same expired timer at zero delay. The demand and ticket retain their
original deadline and grace; terminal classification, GPU completion ownership,
and retirement deadlines are unchanged. A new demand identity independently
rearms its presentation wake. The next-wake result also retains its typed reason (`PrimingDeadline`,
`PresentationDeadline`, `FrameBoundary`, or `AudioDevicePoll`) so a host may
select a suitable wait primitive without reconstructing Engine timing policy.

Paused and natural-end demands remain untimed. Prefetch is advisory,
playback-only, slack-only, and cannot displace visible current-frame work.

When either Synthetic or Audio Device Clock Master reaches natural end, the
Engine invalidates the prior realtime demand and publishes a new untimed demand
for the exact final frame before settling in `Ended`. It must never clear a
terminal marker while retaining the old demand identity: that would revive an
already presented frame and allow redundant timeout work to emit a second
terminal delivery.
An explicit `Pause` is also an output-settlement command. If the exact
Paused/Ended untimed demand already terminated without leaving a presentable
output, the Engine issues one fresh untimed demand for the same coordinate.
It reuses a still-pending exact demand and never creates an autonomous retry
loop; only a new command or another authoritative transport transition can
establish new presentation authority.

## Frame request scheduling

For slow CPU effects during forward 1× Window playback, nearby working-frame
costs can move a speculative request up to six frames ahead. A missed first
frame can seed the estimate. Neither a measurement nor a completed speculative
frame grants presentation authority. Seek, raster and quality changes must
revalidate the target. During independent CPU raster growth, retirement may
overlap replacement only if the idle processor opts in and both owners fit
the existing budgets. Software decode can retain a distinct predecessor in
place of a proven duplicate. Only actual drain confirms the last frame's
finite end.

`mondrian-core::execution_work` defines the small cross-domain Interface used
to compare execution reports: `ExecutionPriority`, an opaque
`ExecutionDeadline<D>` lowered with one admission-time remaining budget, and
`ExecutionTerminalEvidence`. It deliberately contains no task enum, queue,
worker pool, retry rule, or resource budget. The Frame Work Broker remains the
deep realtime lifecycle Module described below; waveform analysis, thumbnail
execution, and proxy generation each independently own bounded admission,
domain scheduling, cancellation, retention, and terminal evidence; Export must
retain its offline resource policy as it adopts the same language. Sharing this
Interface never authorizes automatic background work to contend with realtime
frame or audio work. The App resource coordinator may independently grant one
explicit user Export its reduced realtime resource policy; that queue remains
behind its own safe-boundary gate and Critical pressure closes the grant.

`FrameWorkBroker<K, D, P>` is the Playback Module's codec- and UI-independent
request-lifecycle Interface. `K` is an opaque Adapter key, `D` an opaque
deadline value, and `P` an opaque execution payload; the Broker
interprets only:

- `FrameWorkClass::{Playback, Interactive, Still}`;
- `FrameWorkPriority::{Current, Prefetch}`;
- `FrameInFlightDeadlinePolicy::{Cancel, FinishForLocality}`;
- an optional in-flight cancellation budget measured from execution dequeue;
- `FrameWorkResourceScope::{Shared, Media(MediaWorkReservationIntent)}`;
- a monotonically increasing latest-wins generation;
- an optional opaque `FrameDemandIdentity` carried for terminal reporting;
- a strict nonzero pending-request budget.

The Module stores and returns `D` but never compares it directly. Admission
also carries the remaining duration sampled beside `D`; the Broker lowers that
duration once into its own Monotonic Runtime Clock. Every deadline still owns
queued expiry and completion-time `OnTime`/`Missed` classification. The typed
in-flight policy independently decides whether that same instant requests
cooperative cancellation from a lease that already started. Each pending entry owns one atomic
`FrameRequestBinding<D>` containing generation, priority, semantic class,
physical-resource scope, Frame Demand identity, and deadline. Resource scope is
not a cache-key substitute: it proves that a queued payload or in-flight lease
already owns the exact kind of physical reservation required by the binding.
The separate execution budget is carried by submit and payload-free rebind
contracts, lowered from the lease's original dequeue instant, and requests
cancellation regardless of presentation-deadline locality policy.

Only playback-class work may prefetch. Current work may evict prefetch; realtime
current work may additionally evict deterministic still work; still work cannot
evict realtime current work. Ordinary frame advance within one Playback Epoch
does not rotate generation: the frame belongs to the opaque request key, while
generation identifies a seek/restart or interpretation discontinuity. Starting a newer generation makes older work
ineligible, but late results are still classified explicitly as `CacheOnly` or
`Stale` rather than being allowed to mutate visible state. Cancellation and
expiration remove pending ownership synchronously. Ordinary cancellation
invalidates a matching execution lease; stalled-presentation expiration instead
may detach a same-generation `FinishForLocality` lease from publication
authority while retaining its decoder-locality obligation. An already executing
Adapter must still poll `execution_cancellation` cooperatively and resolve its
execution lease before any result handling.

Stalled-presentation expiration is restricted to `FrameWorkClass::Playback`.
For a deadline-bearing Playback-current binding, the Broker expires pending
publication authority at the exact absolute monotonic deadline lowered during
admission. Re-observation may lower the same owner deadline with a smaller
remaining budget but cannot renew it. The generic 250 ms stall age applies only
as a fail-safe to malformed Playback-current work admitted without a deadline;
it never extends a valid Frame Demand opportunity.
Interactive work has latest-wins generation cancellation but no presentation
deadline; applying the playback stall age to a stable scrub can prevent a slow
source-open or GOP seek from ever completing. Still work is likewise excluded.
The App Adapter also suppresses this shorter expiry while the Engine is in
`Priming`; bounded preroll owns its own deadline and must get one opportunity to
establish the cold software-decoded first frame.
Expiring a Playback-current binding also invalidates every retained Timeline
wait or ready evaluation that names that exact physical media key. The expired
Broker binding has no publication owner, so retaining its dependency level
would suppress replacement admission and leave the next demand permanently
Loading. An in-flight `FinishForLocality` attempt may still complete cache-only,
but it cannot keep the expired evaluation authoritative.

Submission distinguishes `DroppedObsoleteGeneration` from
`DroppedBackpressure`. The former has no admitted owner and therefore cannot be
projected as pending work or wait for a completion that will never exist. The
latter means the bounded pending/queue window is occupied by admitted work; an
Adapter may defer only while that existing owner has a completion, cancellation,
or lifecycle retry edge. Obsolete-generation diagnostics are not counted as
capacity backpressure.

An Adapter that has not yet acquired a move-only payload calls the Broker's
payload-free `bind_existing` seam first. It may update only same-key,
same-resource-scope queued work while retaining the original payload, or rebind
a compatible in-flight lease. A missing or different scope returns
`NeedsPayload` without changing Broker state; only then may the Adapter acquire
physical capacity and call `submit`. This ordering prevents repeated UI
evaluation from charging the same current demand twice and prevents metadata
promotion from silently dropping a queued physical lease. If a newly acquired
payload loses a later ordinary submit race, move/drop semantics release or
replace that exact lease.

Sustained-pressure suppression is applied only after that payload-free exact-key
binding attempt. A speculative decode for the demanded key is promoted to
Current and receives the immutable demand identity/deadline even while other
realtime work exists. Pressure may defer acquisition of a new payload behind a
different observable realtime owner; it cannot strand Current behind its own
Prefetch lease or return a deferred state with no completion/retry owner.

The Broker, not an opaque Adapter payload timestamp, owns queue-wait authority.
Every dequeued `FrameWorkExecution` carries the elapsed time since its latest
compatible pending binding. A metadata-only prefetch-to-current promotion
refreshes that binding timestamp while preserving the payload, so realtime
Current evidence excludes time deliberately spent resident as speculative
Prefetch work.

Physical decoded-media capacity preemption is deliberately two-step. A Current
reservation first cancels at most one queued Prefetch payload, whose move-only
work lease is released by that removal, and retries admission. If no queued
Prefetch exists, the Adapter may ask the Broker to mark at most one
not-yet-completed, not-already-preempted in-flight Prefetch for cooperative
preemption. That request never removes its pending/in-flight registry entry and
never releases its physical charge early. The worker observes the typed
cancellation through the persistent logical observer, returns or drops its
payload, publishes normal completion availability, and only then may one pending
current candidate retry. Any concrete codec checkpoint is recorded separately
by the media Adapter.
Repeated polls cannot repeatedly count or preempt the same lease, completed work
is left for the completion pump, and neither path busy-waits on capacity.

`Cancel` is the conservative default and remains mandatory for speculative,
interactive, Still, heterogeneous visual, shutdown, and superseded work.
`FinishForLocality` suppresses `DeadlineExpired` for an already-running lease
and permits stalled-demand expiry to detach that exact same-generation attempt
from presentation. Detachment is permanent: the expired demand is terminal, a
later same-key demand cannot adopt the attempt, and its resolution has no
binding and is at most `CacheOnly`. Close, generation advance, explicit key
cancellation, Prefetch/Still preemption, queue expiry, and exact late evidence
remain authoritative. A Viewer-only generation rotation inside the same
Playback Epoch and unchanged Sequence/Project author authority is a narrow
exception: dimensions, monitor/color output contracts and presentation-source
changes first detach any running Playback current or prefetch lease. An on-time,
reusable media result resolves `CacheOnly` without publication and may enter its
exact-key bounded media cache while the decoder Session keeps forward locality;
a deadline-missed result remains non-cacheable. A later seek or
authoring/lifecycle generation rotation
cancels that detached lease normally. The media Adapter selects this policy only for
`Current + PlaybackCursor`: crossing one frame's presentation deadline must
drop that presentation opportunity, not destroy the worker-owned demux/codec
Session needed by the next sequential frame.

Expiration evidence reports actual removed queued payloads separately from
retained in-flight locality attempts. App diagnostics count only the former as
queue cancellation. A detached, deadline-missed completion may preserve decoder
Session locality but cannot publish or enter the Preview Frame Store.

The Broker timestamps pending admission, execution-lease start, and invalidation under that
same lifecycle lock. `execution_cancellation_evidence` atomically classifies broker
closure, supersession, current-over-prefetch preemption,
realtime-over-still preemption, and deadline expiry when the lease policy is
`Cancel`, plus execution-budget expiry; it carries both the corresponding invalidation or
competing-request age and the lease age from the same clock sample. Starting a generation, canceling/expiring a binding,
changing semantic class, eviction, and completion-driven binding removal all
refresh this state. `ReusedInFlight` requires a real locked-registry attempt
with exact generation, demand identity, key, and class. A cross-binding request
queues a bounded fallback; a reusable old completion atomically consumes the
new binding and removes that fallback. If the fallback has already started,
same-generation `Playback + FinishForLocality` work permanently loses
publication authority but is allowed to return normally so its worker-owned
stateful decoder is not torn down. Explicit key cancellation, capacity
eviction, semantic generation advance, preemption, and shutdown stamp an
authoritative invalidation and still cancel that lease. Non-reusable completion
or failure leaves the fallback self-progressing. Beginning a generation immediately prunes older
pending/queued fallback work but retains in-flight leases for cancellation or a
later explicitly queued rebound. The Viewer-only, same-Playback-Epoch locality
rotation is narrower: it rebinds queued `FinishForLocality` Playback work to the
new generation before pruning, so a bounded forward queue survives output-only
changes without regaining stale Viewer publication authority. A compatible
decode-representation rotation (for example Full to Half Preview resolution)
uses a still narrower boundary: an already-running `FinishForLocality` lease
loses publication authority but may finish to preserve its worker-owned codec
Session, while all queued old-representation work is pruned. This prevents both
an avoidable decoder reopen and starvation of the new representation by stale
prefetch. A compatible
same-key request that rebinds in-flight work
clears the temporary invalidation timestamp, so latest-wins reuse is not
mislabeled as cancellation. Adapters may translate the generic disposition and
monotonic age into domain-specific diagnostics, but cannot reconstruct policy
from separate freshness, competing-work, or timestamp queries. The Broker does
not own codec-specific reasons. Stable Broker diagnostics separately count the
first transition to generation invalidation, exact-binding invalidation, and
same-generation in-flight binding detachment retained solely for Playback
decoder locality.
This preserves enough evidence to distinguish an erroneous semantic rotation
from an explicit key/binding removal without sampling private queue state.

Cancellation acceptance measures two non-overlapping intervals from the same
execution: authority request to `LogicalCancellationObserved`, then that
logical observation to worker return. Product policy requires the first
interval to be at most 5 ms for every work class. Cooperative work must return
within 50 ms for Playback and Interactive work and within 500 ms for
deterministic Still work. The bounds are inclusive.

One narrower ownership class exists for an admitted native startup call that
provides no interruption API. FFmpeg `avcodec_open2` is such a call:
`AVIOInterruptCB` interrupts protocol and demux I/O, not codec construction.
A cancellation first observed immediately after an Opened/Replaced Session with
a nonzero Session-open duration is therefore recorded as
`UninterruptibleNativeStartup`, not as cooperative cleanup. Its owner must
return within 500 ms, remains counted in the raw cancellation latency, cannot
publish, and does not release its execution or residency lease early. The
separate logical observer still authorizes the bounded cross-lane Current
replacement described below. No other codec, seek, decode, copy, demux, process
retirement, or output-lease path may use this classification.

Total execution lifetime remains diagnostic because work completed before
cancellation authority existed cannot be charged as cancellation latency. The
Broker stamps physical worker return before observer/channel teardown; later
sampling uses that completion stamp and cannot extend return latency. A logical
observation is scheduler evidence only; the media Adapter must separately
report a concrete codec/demux checkpoint, and publication remains forbidden
until the execution lease has returned and resolved.

`wait_for_execution_terminal_state` waits under the same lifecycle lock and
Condvar for `Canceled`, `Completed`, `Missing`, or caller-bounded `Timeout`.
Submit/rebind, cancellation, completion, removal, and close publish through
that condition variable, so an execution observer cannot lose a wake between
checking the predicate and sleeping.

Failure has the same atomic terminal-authority rule as successful completion.
An old or preempted execution may publish a failure only when
`fail_execution` consumes its exact latest binding. A queued or already
dequeued fallback for the newer binding is preserved; the old failure produces
no terminal evidence and cannot overwrite generation-scoped failure memory.

Completion resolves against the latest binding in the same lock operation that
removes pending ownership. A reusable result for the same opaque key may adopt
a newer demand identity/deadline; this is required when a seek or refreshed
demand reuses an already decoding frame. A canceled execution is not reusable:
if its generation or demand identity is older, it returns Stale and leaves the
newer binding pending. This prevents the old worker-result identity from being
rejected after it has already consumed the new request.

The Broker owns the blocking queue and execution-lease registry, but not worker
threads, decode sessions, `Instant` to `MonotonicTimestamp` projection, or media access modes. The current App media
Adapter maps `PlaybackCursor`, `ScrubCursor`, and `RandomAccessStillFrame` onto
the three semantic classes and projects generic diagnostics into its report
schema. The Condvar queue, semantic lane selection, capacity reservation, and
deadline dequeue now live behind the playback-owned Interface without importing
FFmpeg types.
The selected worker lane is captured on the execution lease at dequeue. Broker
diagnostics derive in-flight priority, class, lane residency, and cross-lane
invariant evidence from the same locked registry. The App Adapter may rename
those fields for its report schema, but cannot reconstruct worker activity with
atomics or access-mode conditionals.
Every current work class normally retains semantic lane affinity. Playback runs on
Playback/Any, scrub on Interactive/NonPlayback/Any, and exact still work on
Still/NonPlayback/Any. This prevents one request stream from cold-opening a
decoder/device session on each idle worker and prevents deterministic still
decode from occupying the realtime playback lane. Parallelism remains
available through lanes whose declared acceptance spans the class rather than
through implicit cross-lane stealing. A shared NonPlayback lane may borrow the
oldest unbound Playback Prefetch only while the dedicated Playback lane is
executing a Current request. Once the App has selected a worker to open an exact
physical source, the request carries that worker affinity through queued
Prefetch-to-Current rebinding. `Any` remains the single-worker fallback. This
lets cold-source preparation overlap current decode while ensuring that the
worker-local FFmpeg Session opened by that preparation owns every later
continuation for the same source. Affinity is scheduling metadata rather than a
second request authority; pending bindings, leases, deadlines, and completion
remain Broker-owned. One bounded current-work failover is explicit: when a
live Playback-lane execution already has authoritative cancellation evidence,
an idle NonPlayback lane may dequeue one `Current + Playback` replacement.
That authorized replacement outranks ordinary Interactive and Still current
backlog so sustained non-playback demand cannot starve playback recovery. It may
never substitutes a Prefetch for that current recovery, never admits a second live cross-lane replacement,
and does not release the old execution's resource lease. The generic Broker
does not assign codec threads; the App media Adapter must cap a cross-lane
replacement at the NonPlayback worker's CPU share so recovery cannot overlap
two full-machine software decoders. The current App instantiates Playback plus
shared NonPlayback workers, and on a sufficient CPU budget a third Still
worker. Static Timeline sources carry Still-worker affinity while retaining
Playback work class and deadline semantics, so slow image probing cannot occupy
either moving-source Session owner. One Any worker remains the constrained-CPU
fallback; the generic Interactive lane is not a separate production pool.

Worker-lane affinity is necessary but does not by itself bound native decoder
residency across a transport transition. The App Preview Runtime therefore owns
two mutually exclusive physical residency families: `PlaybackCursor` belongs
to Playback; `ScrubCursor` and `RandomAccessStillFrame` belong to Interactive.
Every worker-local context contains separate bounded sets for those families;
lane and Session family are independent because NonPlayback may own an
explicitly affined cold Playback source. When the family changes, the Runtime
removes only Frame Store entries carrying nonzero decoder resource units,
publishes a worker-lifecycle revision, and waits for every worker to retire the
obsolete Session set before admitting new-family decode. CPU media frames and independently usable final
Viewer outputs remain resident. The Broker owns only the revision and
lost-wakeup-safe Condvar interruption; it does not decide which workers retire
or interpret media access modes. A stale acknowledgement is revision-scoped and
cannot satisfy a later transition. If a published native output still pins the
obsolete family, the worker records a family-scoped pending retirement and
acknowledges the directive so the separate active Session set can proceed. It
performs the deferred destruction on its next lifecycle observation after the
last family output releases. Final teardown verifies both sets and all external
leases are gone. This preserves thread-affine FFmpeg destruction and bounded
transition latency without conflating the two families.

Admission across the pending-binding window and worker queue is transactional.
The Broker first computes one eviction that can satisfy every active capacity
constraint—preferring a queued candidate when the same key can open both
windows—and mutates no state until that plan is known to succeed. A rejected
submission therefore cannot consume an in-flight binding, alter an existing
class binding, or partially evict queued work. Realtime-current still
preemption follows the same plan/apply rule rather than acting as a separate
best-effort side effect.

Window and headless Adapters must use this same Interface. Deterministic tests
exercise 100 latest-wins seeks with bounded pending residency and prove equal
admission/completion semantics for both Adapter shapes. This is a structural
test seam, not evidence that licensed 4K Main10 or 30-minute reference-machine
gates have passed.

Heterogeneous Preview visual work uses an independent bounded
`FrameWorkBroker` instance rather than a UI task queue or an extension of media
decode ownership. Its opaque key is the complete semantic visual fingerprint;
generation, Playback epoch, demand identity, class, priority, and lowered
deadline remain explicit. A dedicated serial worker executes only the atomic
CPU-prefix batch. Success returns the move-only execution lease with the pixel
result instead of completing it, so the same Broker authority crosses App
polling, Viewer recording, queue submission, and actual GPU completion.
Renderer failure or panic consumes only the latest compatible terminal binding;
deadline expiration becomes `Late` for the exact current Playback demand;
supersession releases the old attempt without consuming a newer binding.
Window completion callbacks are correlated by `FrameExecutionId`, and Headless
retains the exact submitted owner until its callback is observed. Both
therefore resolve at most one terminal outcome through the same visual Broker
lifecycle.

## Frame Delivery

Terminal outcomes are:

- `Ready`: a correct current output became usable through a Presentation Adapter
  before its deadline. Decode/cache readiness alone is not sufficient.
- `Late`: correct result completed after its deadline.
- `StaleAvailable`: at the demand deadline, policy closed the demand while a
  previously presented frame could remain visible.
- `Degraded`: an explicitly allowed temporary resolution, HDR-to-SDR path, or
  adjacent-GOP approximate frame shown during active pointer scrubbing was
  executed and reported. Decode backend selection is independent evidence: an
  exact on-time CPU fallback remains temporally `Ready`.
- `Blocked`: correctness/capability policy forbids presentation.
- `Canceled`: superseded epoch, demand, or latest-wins request.
- `Failed`: execution error not classified as a policy blocker.

`FrameDeliveryCandidate` carries only exact demand identity and proposed
terminal kind before completion. Terminal `FrameDelivery` additionally binds
the one real `completed_at`; no Adapter may submit a delivery and timestamp as
separate arguments. Source time, decode/import/render/presentation path, source
fingerprint, color contract, reason, and stage durations remain in the owning
media/Viewer diagnostics and are correlated by demand and candidate identity;
they are not duplicated into the Engine command payload.

`FramePresentationTicket` is the Playback Module's opaque Interface for final
presentation. It binds the exact demand identity, authoritative optional
`MonotonicTimestamp` deadline, and an allowed quality of Ready or Degraded. CPU,
Window GPU, and headless GPU Adapters call `complete_at` with their actual
completion timestamp; only this Module classifies timed work as Ready/Degraded
versus Late. An untimed paused-seek ticket cannot become Late, but its exact
identity is still invalidated by the next demand. Adapters never compare or
reconstruct deadlines themselves.
The App presentation Adapter does compare the opaque ticket identity with the
Engine's currently pending demand before submitting completion. A GPU result
that finishes after supersession is silently retired: it is neither evidence
for the new demand nor a rejected terminal delivery. This identity guard does
not interpret the deadline or manufacture an outcome.

Engine application returns one non-cloneable `FrameDeliveryApplication`. Only
the Engine can construct it, and its private fields bind the submitted terminal
delivery, acceptance, post-application snapshot, exact accepted target, and
the optional `PlaybackClockPhaseObservation` sampled at the delivery's same
`completed_at`. A rejected stale application has no target or phase and cannot
advance Engine time. Presentation Adapters must not infer acceptance from
snapshot mutation or secondary Evidence counters: a paused seek can accept a
delivery without changing public transport state, and an allowed temporal or
quality fallback remains `Degraded`. Headless and Window consumers may treat
accepted `Ready` and allowed `Degraded` as presentable; `Late` remains
non-presentable for the current demand.

Output publication and ticket completion cross one UI-independent App
coordination seam. The Adapter must finish every fallible or potentially
blocking preparation first, then hand the seam a typed
`FramePresentationPublication` carrying only a bounded, infallible visibility
commit. The seam itself samples the monotonic runtime clock at that commit boundary, maps it
once to Playback time, and rechecks the complete ticket identity and deadline.
A `Late` ticket is consumed without running the commit; a stale ticket or
rejected preparation drops the receipt without promoting output. For an exact
`Ready`/`Degraded` ticket, terminal Playback acceptance and the prepared
visibility commit form one synchronous transaction with no fallible operation
between them and therefore require no best-effort rollback. Sampling before
preparation, publishing through a boolean callback, or registering output and
then trying to repair failed evidence are prohibited. A missing ticket is
publishable only when the Engine truly has no active demand. A terminal
delivery consumes presentation authority but does not make the still-active
demand disappear, so an unregistered no-ticket retry cannot overwrite Viewer
output after `Late`, `Failed`, `Canceled`, or `Blocked`. A missing or stale
ticket while an active demand exists is lost authority. The typed result is
`Presented`, `NoDemand`, `DroppedLate`, `OutputRejected`, or `LostAuthority`;
Window and Headless Adapters may not collapse it to a boolean. While transport
is running after a terminal non-presentable delivery, Preview may retain an
already published exact output but must return Loading for any unregistered
no-ticket retry until the Engine issues another demand.

There is one bounded alias case that does not perform a visibility commit. A
complete current-plan evaluation may prove that its exact `PreviewOutputKey`
already names the continuously retained semantic output and the Adapter must
separately prove that the same physical output lease is still current. The
candidate is then marked `already_visible`; Headless may synchronize its fresh
ticket after the deadline without inventing a late publication. The App
classifies visibility no later than the ticket deadline, conservatively
producing `Degraded` when proof arrived after it, while the terminal delivery
keeps the real current monotonic observation time. This exception cannot be
used by a new buffer, a stale ticket, a key-only match without the physical
lease, or a candidate that has not completed canonical Timeline evaluation.
Fresh candidates still run deadline preflight before recording GPU commands.

A bounded Headless observation must close the exact sampled demand, not merely
wait for `Ready`. Ordinary and callback-completed publication carry the accepted
Playback presentation receipt, including its delivery kind and completion time.
Publishing a usable output does not promote an accepted `Degraded` delivery to
`Ready`; realtime observations and Golden capture retain that distinction. If
preflight or completion consumes that demand as `Late`,
the gate records a non-ready terminal sample and applies its unchanged quality
threshold; it must not wait for an impossible no-ticket retry or relabel the
sample as ready. Initial/preroll and paused-still probes still require an exact
usable output. During startup priming, expiry of the bounded hold may advance
the authoritative Clock only when the current frame is not presentable or the
Adapter never reported a future-media prefix. Once the current frame is
presentable and a fresh Adapter observation proves that preservable future
media still has a shorter ready prefix, the expired timer cannot bypass that
explicit readiness fact. Preview result publication owns the next wake; the
Engine returns no already-expired timer that could busy-spin the Window event
loop. A failed or unavailable prefix must publish a changed observation or
health fact rather than freeze an obsolete loading claim.

Pressure recovery may advance the quality revision while a terminal Headless
observation is closing the same Epoch and timeline frame. The observation then
retires the superseded demand and retargets only a newer, internally consistent
current demand for that exact coordinate. It clears every old candidate and
physical-output binding before retrying. An Epoch change, coordinate change,
quality regression, missing replacement demand, or inconsistent replacement
identity remains a terminal contract failure; the rule never lets old pixels
satisfy a new representation policy.

Headless readiness uses one candidate rule in startup, realtime, paused-still,
and validation paths. Ordinary queue-ordered publication is usable when its
exact semantic binding and physical output binding both remain current; the
later GPU callback retires the move-only owner and supplies completion
evidence. Consuming the carried demand changes `Some(identity)` to `None` and
is covered only by the same satisfied epoch/quality/frame binding. It cannot
cover a new demand, Epoch, quality revision, coordinate, or missing physical
output.

`app::headless_realtime_playback` is the single validation/test coordinator for
realtime intervals and terminal-opportunity closure under that rule. Every
interval preserves the fixed order Clock advance -> Preview pump -> exact
candidate reconciliation -> bounded successor and lookahead ->
revision/deadline wait; production A/V intervals prepend Audio pump, while
video-only intervals record no Audio stage. It owns the candidate binding state
machine, queue-visible versus callback-complete distinction, and the one-extra
reconciliation after completion drain. Performance qualification observes
completed executions through a narrow observer; it no longer owns another
copy of the admitted realtime/terminal coordinator. Settled readiness,
preflight, recovery, and drain helpers remain separate bounded phases that
reuse its candidate transition and publication primitives. The Module is
compiled for `validation` as well as tests, including the same successor,
physical-output, work-watch, and retry seams.

Audio Device admission consumes three independent owner facts: Playback proves
the complete preservable near-media prefix, the Viewer Adapter proves the exact
immediate physical successor, and the renderer prewarms the discovered cold
activation's GPU input contract. Farther ticketless GPU staging remains bounded
to one new preparation per coordinator turn and is opportunistic; an asynchronous
Timeline evaluation at offsets two through six cannot hold the clock after those
three required facts are satisfied.

COL-047 endurance execution wraps this coordinator with one validation-only
`PersistentTimelinePlaybackPhase`; it does not add another playback loop. The
owner freezes the active Sequence ID/revision, Project Author Generation, and
the frame-zero coordinate at startup, admits a non-looping fixture at the
prepared workload's exact program rate (60/1 or separately approved 60000/1001),
with one guard frame beyond the required presentation count, and pumps
the App-owned physical Audio output. One accepted interval must prove the
departed exact picture ready, remain under Audio Device Clock, and advance
exactly one frame in the same Playback Epoch. Natural end, author/transport
drift, clock fallback, skipped progress, picture unavailability, and execution
failure latch permanently. Owner snapshots read each domain's internally atomic
diagnostics while the native-scheduling residency remains active; the caller's
observation interval is the cross-domain envelope. Settlement remains an explicit
operation for seek, device/surface reopen, and consuming shutdown. This proves the
production Timeline A/V transport but is intentionally not Reference Output
clean-feed evidence: that downstream branch must originate from the canonical
full-raster working Program Output and public Audio Program, never Viewer
presentation pixels.

A `HeadlessRealtimePlaybackSession` creates one Preview Runtime, installs that
Runtime's completion waker on the exact GPU Adapter, derives hardware-decode
admission from the same device generation, and exposes no mutable paired
resources while realtime execution is active. A fresh private driver enters
native playback thread scheduling only from `begin_realtime` to
`finish_realtime`; the session itself and all settled setup/diagnostic work are
not native-scheduled. Endurance shutdown consumes that paired session and
best-effort deactivates an interrupted driver before synchronous resource
closure; separately constructed Preview/GPU/driver owners are not closure
evidence.

The native CPAL A/V qualification entrypoints enter that same residency before
startup qualification. They use its current A/V opportunity and production
intervals to prepare the immediate successor, release video Priming, and acquire
the Audio Device Clock. The controlled device recycle and observation tail keep
the same driver. Qualification only observes callback, clock, generation, and
stability evidence; a separate current-frame polling loop cannot start transport
because it omits the production successor readiness gate. The existing startup
and recovery deadlines and one-second stable-device requirement remain intact.
When the external CPAL fixture also contains video, the gate authors that same
imported media on the video track at its probed full raster, retaining the
30000/1001 program cadence. Audio-only fixtures retain the generated picture.
Reports identify the video probe and actual decode/GPU execution diagnostics so
separate audio and video tests cannot masquerade as coupled media qualification.

Every presentable Preview result carries the ticket captured by the same
evaluation that produced it. This includes a new GPU output, a CPU raster, an
already-current registered output, and the semantic transparent canvas.
Window and Headless consumers finalize that carried ticket through the same App
coordination seam; they may not resample `pending_frame_demand` after the result
crosses an Adapter boundary. Window keeps one admitted visible-output state:
Loading, a superseded candidate, and a Late completion preserve that state only
as stale and cannot replace it. Transparent output follows the same
ready/stale lifecycle even though it has no texture payload.

Running Viewer execution additionally owns one capacity-one immediate-successor
slot. Successor work is ticketless and binds the exact Playback Epoch, quality
revision and frame separately from the complete pixel-output identity. This
separation is required because two adjacent coordinates may legitimately
resolve to identical pixels: evaluation of frame N is not proof that frame N+1
was evaluated, while a proved identical successor can safely alias the one
already-visible physical artifact. A different ordinary GPU result owns an
independent prepared physical lease; a blank Program owns an explicit
transparent successor. Neither slot changes the current Viewer, consumes a
future Frame Demand, extends a deadline, nor survives Preview-generation
rotation. Promotion requires current-coordinate evaluation. An exact intent match
promotes
directly; after that current coordinate independently proves the same complete
output identity, it may adopt the already-rendered prepared artifact while using
only the current demand's presentation ticket. Pixel identity never transfers
future-frame authority by itself. Late cleanup is artifact/submission-scoped and cannot erase
or revive a newer prepared result.

For Headless realtime playback, an exact semantic and physical prepared match
is promoted immediately after the Clock advances across its frame boundary.
That deadline-bound promotion precedes the general Preview result pump and GPU
callback retirement. A distinct prepared texture still commits its physical
slot only inside the App's accepted publication closure at the real commit
instant. Queue-order readiness proves preparation, not earlier visibility;
only an exact continuously visible alias can inherit the boundary timestamp.
Native-memory observation and the next immutable resource
decision run after candidate arbitration on every successful turn, so resource
maintenance cannot consume the presentation budget of an already-rendered
successor.

If the exact Preview delivery consumes a pending demand between a candidate
attempt and its physical-current observation, Headless upgrades the original
sampled binding in place. The resulting receipt therefore retains the demand
identity that owned the pre-clock opportunity even though the live transport
snapshot correctly reports no pending demand after acceptance.

The immediate-successor GPU slot is complemented by a six-entry,
Adapter-owned CPU-complete staging horizon. Five entries cover coordinates
`current+2` through `current+6` (or the reverse-direction equivalents); the
sixth permits an immediate successor blocked on GPU admission without
evicting that horizon. These entries own neither a GPU submission nor a
physical/semantic publication. When a clock displacement lands directly on a
staged coordinate, the Adapter may attach the freshly captured current
presentation ticket only if Preview generation, Epoch, quality revision, and
frame all match. Authoring, display, resolution, seek, or quality rotation
therefore retires the entry through RAII. Heterogeneous effect work retains its
original Broker purpose and is deliberately ineligible for this ticket
transition; it re-enters the ordinary current-demand execution path.
Adapters fill at most the nearest missing staged coordinate per coordinator
turn. Repeated turns converge on the horizon; one turn may not burst three
speculative evaluations into the media/visual scheduler and compete with the
current Playback demand. Qualification keeps its independent four-frame
maximum recovery displacement; the larger ownership horizon cannot relax that
acceptance rule.

Once AudioDevice owns time, the pre-clock interval path refreshes the existing
Audio Device observation and retains existing lookahead owners. The Engine may
advance the transport coordinate and refresh its demand from that observation;
this pump does not freeze the transport coordinate. Before Audio Device handoff,
the same path may fill PCM without publishing clock authority.

A timed picture that is terminally `Late` during steady Audio Device playback is
not renewed against another deadline. When the previous physical output remains
available, the coordinator records one stale interval and advances from the live
device observation. It never relabels that interval Ready. Missing physical
output and explicit `Unavailable` remain failures. Initial startup and device
recovery still require an exact, physically present Ready picture before the
production A/V window can begin or resume.

After an exact boundary presentation completes, the coordinator may add one
nearest missing staged coordinate. This rolling replenishment replaces the entry
consumed as the new immediate successor without allowing distant staging to
precede the current frame's publication.

`app::viewer_gpu_publication::ViewerGpuPublicationSlots` is the sole physical
ownership Module for this contract. It retains one current and one prepared
publication, each binding the semantic output key, process-local submission,
Adapter artifact, and move-only renderer lease. Window supplies an external
texture key and Headless supplies its validation output; neither Adapter owns a
second promotion rule. Exact promotion returns any replaced owner for ordered
Adapter cleanup, exact submission retirement cannot touch a replacement, and
device-generation retirement drains both slots. Accepted Transparent/CPU
output, spatial-presentation change, or semantic/physical disagreement also
drains both slots and clears their exact semantic artifacts before reevaluation;
there is no path that silently drops a prepared lease while leaving its
semantic successor advertised.

Playback acceptance keeps execution conservation and presentation coverage as
two independent invariants. Every completed new GPU execution has exactly one
physical disposition: `PublishedCurrent`, `PreparedSuccessor`, `Released`, or
`TerminalRejected`. A prepared successor is therefore classified execution,
but it is not current presentation evidence. Only exact promotion/alias
completion increments the separate unique `(Epoch, target frame)` presentation
coverage. Qualification fails on either an unclassified execution or
insufficient unique presentation, so successor preparation cannot be mistaken
for a displayed frame and cannot make a correct speculative execution look
leaked merely because it was not published immediately.

The already-visible alias is the sole exception to sampling a new visibility
timestamp: after the Clock crosses its exact frame boundary, Window or Headless
may complete the new ticket at that same boundary observation because the
correct physical pixels were continuously visible and the commit only
synchronizes semantic ownership. A distinct buffer, texture, transparent
transition, or any fallible work must use the ordinary real commit instant;
backdating it is prohibited. Heterogeneous Viewer execution is not silently
treated as prepared by the current ordinary-successor Adapter: it releases the
speculative attempt and executes through its existing current-demand completion
contract until a dedicated prepared heterogeneous ownership protocol exists.

Widget `Ready`, `Blocked`, and other payload-free lifecycle values are
post-admission projections only. They contain no demand identity and therefore
cannot mint, rebind, or consume a terminal delivery during later UI feedback
synchronization. A policy blocker may consume a demand only at a typed Preview
or execution seam that still carries the exact identity; otherwise it remains
diagnostic while the authoritative demand is left for exact completion,
expiration, or supersession.

Terminal authority ends as soon as the Engine accepts one delivery. Preview
Adapters may attach an identity or deadline only from `pending_frame_demand`,
not merely from the last active demand. Scheduler-current work can outlive that
authority when presentation wins a race with redundant decode work. Expiration
must still cancel and release all such work, but may publish at most one `Late`
and only when its identity equals the Engine's still-pending demand. This keeps
the one-terminal invariant at the Playback/Preview boundary instead of treating
an internal queue entry as permission to revive a completed demand.

The active `FrameDemand` is also the sole source of truth for its target.
Synthetic and Audio Device Clock transitions update position and refresh that
demand atomically. The Engine deliberately has no parallel `active_target`
field: such a duplicate once lagged Audio Device Clock updates and rejected an
otherwise exact current `Ready` delivery. Delivery validation now compares the
terminal fact directly with the authoritative demand. When independent bounded
completion and expiry sources report the same identity in one Preview Pump
turn, only the first still-authoritative fact is submitted; losing race facts
are retired before Evidence rather than mislabeled as rejected deliveries.

Only the Playback Engine interprets a delivery:

- During Priming, one current Ready/allowed Degraded frame plus required audio
  readiness may start the clock.
- During Playing, Late/Canceled video is dropped while clock time continues.
- StaleAvailable preserves UI continuity but never counts as current readiness.
- Blocked enters Blocked when no allowed path exists.
- Repeated Late/Failed/Degraded outcomes enter Recovering according to a sliding
  window, not a single-frame boolean. Degraded remains presentable and may
  satisfy Priming, but it is not healthy evidence for resolution restoration.

The Viewer's immediate `Stale` lifecycle state is not itself a Frame Delivery.
It describes the currently visible fallback while current work is still
eligible to complete. Converting that first stale refresh into a terminal
`StaleAvailable` would consume the one-terminal invariant and force a later
presentation arriving before the deadline to be rejected. Payload-free
`ViewerPlaybackFeedback` therefore emits only correctness `Blocked` as a
terminal outcome. A Ready lifecycle must be paired with an exact presentation
delivery carrying the original demand identity. Worker/deadline scheduling owns
Late, Canceled, Failed, and any future deadline-classified StaleAvailable
outcome.

An active Sequence whose current Program evaluation has no visible elements is
not unavailable: Preview publishes an exact texture-free `Transparent`
presentation. Window and Headless Adapters may complete the current Frame
Demand only with its normal Presentation Ticket. This prevents blank Timeline
regions from expiring demands or accumulating false late-pressure evidence.
`NoContent` remains the typed absence for intents that have no active
Project/Sequence output target; it is not a substitute for transparent Program
pixels.

## Quality and recovery policy

The Engine may automatically lower temporary preview resolution under sustained
pressure. The scale is runtime-only, monotonic within a recovery step, bounded
by a configured minimum, and restored only after a hysteresis window.

The App preview scheduler has a separate, deliberately smaller consecutive-late
decode-pressure guard. After two late current decode outcomes it suppresses
speculative prefetch and avoids submitting duplicate current work while a
realtime request is already queued or executing; the next successful
playback-current decode clears it. This value-state machine lives in
`app::preview_scheduler_policy`. It is an execution backpressure guard, not the
Playback Engine's 8-of-12 Transport recovery policy: it cannot enter
`Recovering`, change Clock Master, or lower runtime presentation scale.

`PreviewExecutionCoordinator` borrows are confined to one state transition and
must end before the Adapter invokes prefetch, Broker pruning, presentation, or
any other operation that can observe execution state. In particular, candidate
selection first materializes an owned `PreviewCandidateDecision`; branches act
on that value only after releasing the coordinator borrow. This keeps the
single-threaded state machine non-reentrant without replacing its explicit
ownership with a lock or duplicating pending/current policy in callers.

Hardware-path recovery signals are likewise pure scheduling policy. For a
playback-current completion, `app::preview_scheduler_policy` compares the
configured hardware request and native-import admission with frame-local decode
provenance, then returns typed `native_import_unavailable` and
`hardware_fallback_not_engaged` facts. The Preview Adapter may count and display
those facts but cannot infer fallback from a capability probe or report schema.

Scrub adaptation is part of the same UI-independent policy Module. Its Adapter
supplies an explicit monotonic observation instant for each request; the policy
classifies a hot source region from request/source locality and combines that
with completed decode latency or forward-decode-budget failure. The resulting
`Normal`, `HotRegion`, `Recovery`, or `SlowLatency` value is only a decoder
strategy hint. It cannot change source time, proxy/original selection, color
interpretation, authored quality, or the requirement that a settled scrub
returns the exact requested frame. Keeping both the thresholds and state out of
the Viewer preserves one deterministic test surface for Window and Headless
Adapters.

The Preview Adapter must execute that policy rather than merely report it. It
uses the single UI-independent `app::preview_quality` contract to normalize the
authored scale to `[0.125, 1.0]` (with a fail-safe `0.5` for non-finite input)
both when applying an author mutation and when consuming persisted state. UI
labels may format this value but cannot define a second clamp or fallback.
It then
multiplies the sequence's user-authored preview scale by the runtime
`Full`/`Half`/`Quarter` divisor before constructing decode, composite, nested
sequence, prefetch, and GPU-output keys. Integer dimensions round upward and
remain at least one pixel. Width/height are part of request identity, while the
quality revision rejects superseded work. The same rule is consumed by Window
and headless paths. Paused and stopped still-frame work uses the authored scale
rather than retaining a recovery reduction. This scale changes spatial work
only: proxy/original media, input interpretation, working/output transforms,
tone mapping, and effect semantics remain unchanged.

Hardware preference is classified from execution diagnostics, never capability
probing. An exact software fallback, an observed hardware frame transferred to
CPU, and a native GPU-resident decoded frame are all temporally `Ready`;
backend choice remains explicit in `PreviewDecodeExecutionSummary`. `Degraded`
is reserved for an allowed temporal approximation or a presentation inside the
late grace window. Decode execution evidence is stored on `MediaPreviewFrame`,
preserved through prefetch and Preview Frame Store reuse, and aggregated across
every media layer before final diagnostics are recorded. It is not attached
only to a scheduler job or demand identity: an already-running prefetch decode
must not lose its fallback evidence when it later satisfies a current demand.
Reference validation likewise derives adaptive-resolution expectations only
from executed temporal-pressure deliveries. Requested-but-unengaged hardware
decode may recommend a proxy or backend recovery, but it cannot manufacture
`Degraded` deliveries merely to force Half/Quarter evidence.
Playback decode validation keeps current-demand queue latency separate from
intentional Prefetch residency. Forward-steady cadence is gated at p95, while
each individual lookahead decode retains a finite five-frame-budget hard cap;
a rare absorbed spike cannot fail a run whose current queue, terminal
deliveries, and phase evidence remain healthy.
The real-media running gate uses accepted terminal `Ready` deliveries rather
than transient polling classifications, and evaluates Frame Store cache,
aggregate hard-grant, high-water, and Viewer budgets while bounded Prefetch
leases are active. Zero outstanding work is a separate shutdown/quiescence
contract and is never required inside the continuous playback window.
External real-media playback validation authors the Sequence to the probed
primary-video extent at preview scale `1.0`. A near-standard probed average
rate is mapped to the nearest supported exact Sequence grid only within 0.1%;
other rates fail instead of creating an invalid authoring state or silently
changing cadence. The report records the authored resolution and Full extent
separately from the runtime minimum scale and extent selected by the production
resource coordinator. A developer smoke gate must execute that selected extent
and reports whether Full actually ran; it cannot promote capacity-scaled work
to Full qualification. A professional authored-Full gate admits playback work
only when the same coordinator selects Full, so a capacity-limited GPU is an
explicit admission-time `NotRun` rather than a late failure or a false pass.
Once admitted, the professional continuous GPU window must execute the exact
authored Full extent before later Half/Quarter recovery can count as valid
evidence.

The Engine must never silently:

- switch between original and proxy media;
- generate or select a proxy;
- change input color interpretation, working/output color space, tone mapping,
  bit depth, alpha semantics, or project settings;
- replace an unsupported effect with an approximate one.

When lower resolution cannot restore deadlines, the session continues dropping
video while audio/synthetic time remains authoritative, and presents a proxy or
hardware recommendation. A correctness blocker stops presentation explicitly.

### Initial policy budgets

These are versioned defaults to validate on the Windows reference machine, not
magic constants embedded in UI code:

| Policy | Initial value | Rule |
| --- | ---: | --- |
| audio preroll target | 120 ms | measured at output sample rate |
| minimum video priming | one presented current frame plus the ready prefix of the bounded future media window (maximum 16 frames) | stale does not satisfy current presentation; pure audio/procedural/end-of-sequence playback has no media lookahead requirement |
| normal play priming limit | 1,500 ms | bounded cold CPU/Long-GOP establishment; fallback may start only without an explicit presented-current + pending-media-prefix readiness obligation |
| seek priming limit | 750 ms | exact current frame remains highest priority |
| interactive control wake while priming | ≤100 ms | pause/seek/close remain responsive |
| recovery pressure entry | at least 8 late/failed current deliveries in the latest 12 | excludes canceled old epochs |
| resolution ladder | `1`, `1/2`, `1/4` | spatial scale only, working/color semantics unchanged |
| healthy recovery exit | 2 continuous seconds with ≥95% on-time current deliveries | ascend one ladder step at a time |
| audio callback uncertainty | at most 1 s for an already-active Audio Device Master | retain the consumed-frame fact, project phase at nominal rate while growing uncertainty by callback age, then hand off continuously to Synthetic; explicit device loss/failure hands off immediately |

Current-frame presentation and media lookahead are independent observations.
The Engine records the terminal current Frame Delivery exactly once, while the
Preview Adapter reports a bounded `VideoPrerollObservation` containing the
exact current `FrameDemandIdentity` plus ready and physically preservable
future media-frame counts. Neither signal can release `Priming` alone. The
required media lookahead is
`min(policy.minimum_video_preroll_frames, preservable_media_frames)`, where the
second value is the complete immediate future media-bearing prefix proved able
to coexist within the Adapter's physical resource and work-admission grants.
Both observation interfaces carry the monotonic instant at which their fact
became available. The Engine validates the complete demand identity, including
Epoch, quality revision, demand sequence, and target, before accepting that
timestamp, so a late callback from a retired demand cannot move
the current Session's monotonic high-water mark. Whichever independent
observation satisfies the second priming condition supplies the Synthetic
Clock reanchor. Startup work therefore consumes no playback phase: for example,
if the second condition arrives at 17 ms on a 25 fps Sequence, the next frame
boundary is 57 ms, and fractional rates retain the same exact rational boundary
with nanosecond ceiling at the runtime seam.
Thus a frame
at the end of a sequence, a pure-audio sequence, or an immediate procedural
frame does not acquire an artificial delay. A consumed current demand remains
visible to Playback Evidence but cannot issue another Presentation Ticket.

If the priming limit expires before a current presentation or before the
Adapter supplies any future-media observation, the session enters Playing
rather than freezing transport indefinitely. Audio Device Master starts when
audio is ready; otherwise Synthetic Master starts. An explicit observation
whose preservable media prefix is not yet ready is different: after current
presentation it keeps the clock in Priming and waits on Preview's work
revision, not the expired timer. Blocked color, unsupported required format,
invalid timeline contracts, and a proved pending media prefix do not use the
timeout escape.

### Production preview execution pump

`app::playback_preview` is the App Module's UI-independent coordinator between
the Playback Engine and the production Preview Adapter. One pump turn:

1. samples `pending_frame_demand` and current transport activity exactly once;
2. asks the Adapter for bounded completion and stalled-current expiration facts
   bound to that identity;
3. applies every exact terminal Frame Delivery through `AppState`;
4. only then captures a fresh borrowed `PreviewExecutionSnapshot`, derives the
   narrow `PreviewVideoPrerollRequest` carrying the Engine's exact active
   demand identity, samples its video lookahead, samples one wall instant after
   that readiness calculation has formed its fact, and submits one timestamped
   `VideoPrerollObservation`;
5. returns visible-change, transport-change, and follow-up-poll facts without
   performing Widget refresh or GPU presentation.

This order prevents completion and expiration from binding against different
demand samples. The preroll request cannot reuse the poll-time transport
snapshot: a terminal delivery may have stopped transport, rotated its Epoch,
or replaced its demand. A presentable terminal delivery during Priming is the
deliberate exception: it consumes the Presentation Ticket while the same active
demand remains the identity of the independent future-lookahead condition.
The fresh request therefore carries `frame_demand`, not
`pending_frame_demand`; the Engine rejects it unless that full identity is
still current. The frame-producing request similarly
captures position, Transport State, Epoch, runtime quality scale, seek source,
Frame Demand identity, and its once-lowered Adapter deadline as one immutable
turn. `AppUiHost` decides only how the pump
outcome affects layout/repaint. The real Headless GPU gate drives the same pump
and therefore cannot maintain a test-only Delivery or preroll policy. The
sampled transport activity also prevents an idle-residency release from using
a stale paused/playing value while a transport transition and result poll race.
The Preview Adapter still owns concrete decode execution, payload adaptation,
result diagnostics, and lookahead observation; it does not own Playback state
transitions or Viewer candidate lifecycle. `app::preview_execution` owns the
complete output key and GPU execution contract consumed by both Window and
Headless Adapters, and atomically coordinates generation binding, pending state,
executed quality, candidate IDs, exact registered-output reuse, and the bounded
transport-qualified successor slot. Cache
residency/eviction remains in the playback-owned `PreviewFrameStore`; GPU/color
mathematics remain renderer-owned. Renderer `PreparedVisualFrameClosure` is the
sole authority for nested time, lookup/cycle/depth, per-Sequence runtime sizing,
color context, Transition/temporal bindings, and instance paths. The
UI-independent `app::preview_timeline_execution` Module only materializes those
typed nodes into nested working-space output, typed media readiness, execution
facts, and mandatory ready-plan identity. The Window
`preview::timeline_evaluation` file is only an Adapter that supplies media
outcomes and records returned execution facts. Prefetch, preroll, and input-color
evidence consume the same Module's read-only media-demand collection instead of
walking nested plans in Window code. Media library/proxy side effects
live in `preview::media_adapter`; decoded/native payload ownership and the single lazy
CPU working-frame adaptation live in `app::preview_media_frame`; resolved Viewer
identity plus GPU execution-layer lowering live in `app::preview_viewer_plan`;
working-linear CPU composition plus Program Output and monitor-adapted raster
execution live in `app::preview_cpu_execution`. Final exact
GPU/raster/stale/CPU output arbitration remains
in `preview::presentation`. These are private deep Modules over the existing
request Interface, not new public seams; the parent coordinates them but no
longer owns their color execution implementations or payload conversion state.

Deterministic Headless fault sequences cover a seek that retires an in-flight
presentation, queued cancellation racing the replacement demand, delayed or
dropped GPU presentation, Audio Device Clock reacquisition, explicit device
loss, and continuous Synthetic fallback. Losing old-epoch facts are retired
before Evidence; only the current demand can consume terminal authority. A
real isolated-demux cancellation probe first establishes the settled output,
retires any queue-published GPU submission, observes Preview work quiescence,
and releases the preceding decoder-family residency. Otherwise the next native
decode may correctly wait for a still-owned output or session lease, and the
probe would be measuring resource backpressure instead of its declared
Seek/PacketRead cancellation seam.

All thresholds live in one Playback Policy value, appear in evidence, and may be
tuned by measured reference-machine data. Tests must pass an explicit policy;
environment variables cannot silently redefine product semantics.

## Frame selection and display cadence

Clock time is converted to the exact sequence frame using rational arithmetic
and the sequence's defined frame-boundary rule. When several frame boundaries
are crossed between event-loop ticks, the Engine demands the newest required
frame; Playback Evidence records a one-frame advance separately from a
multi-frame observation and counts every skipped intermediate target. The
Engine does not enqueue obsolete current-frame work merely to preserve a
one-request-per-frame count.

Direction is part of the sampled Preview transport input. Immediate speculative
work and the bounded preroll/prefetch prefix both follow playback order: frame
`n + 1` forward and `n - 1` reverse, terminating at content end or frame zero.
Deadline duration is derived from phase distance divided by the exact rate
magnitude. No UI or media Adapter may infer direction from request arrival or
rebuild these calculations from floating-point seconds.

Display refresh cadence is an observation, not timeline time. A 24 fps sequence
on a 60 Hz display may present a frame more than once. A 60 fps sequence on a
slower display necessarily records presentation drops while the Clock Master
continues. VSync, occlusion, minimized windows, and monitor migration therefore
cannot change the playback position.

## Audio Playback Engine

The Audio Playback Engine owns device discovery/open/reopen, callback-safe PCM
consumption, render worker generation, buffer watermarks, preroll, underrun, and
consumed-sample evidence. Its Interface accepts directives and returns immutable
observations.

The app Clock/Audio Adapter maps Transport State to one typed permission:

- `Stopped`, `Paused`, `Ended`, and `Blocked` → `Idle`;
- `Priming` → `Preroll`, which fills PCM while keeping callback consumption
  inactive;
- `Playing` and video-pressure `Recovering` → `Consume`.

This mapping is intentionally not a `playing: bool`. Reaching the PCM preroll
watermark during slow first-frame or seek Priming cannot start audio before the
Engine releases the transport anchor. The later `Preroll` → `Consume`
transition activates the same render generation and queue; it does not reprime,
clear PCM, or create a phase correction caused by video readiness. Frame
Delivery pressure never changes this permission while transport remains
`Playing`/`Recovering`; only audio device/underrun evidence may initiate audio
recovery.

Validation shutdown consumes the exact `AppAudioPlayback` owner used by this
mapping and replaces it with an explicit unavailable state before joining its
PCM render and device-lifecycle workers. A separately constructed Audio owner
is never evidence for App Playback closure. Repeated consuming shutdown reports
a never-started inventory; it cannot recreate execution or count an already
retired worker twice.

Playback prefetch has a two-second hard execution budget. A running playback
prefetch is not preempted merely because the next Playback-current demand
arrives: the exact same-key request may promote it, and a different sequential
key still benefits from the Session state and bounded playback ring it builds.
Current and Prefetch may therefore coexist in the bounded Broker queue: Current
retains dequeue priority and charges its Frame Store reservation first, while
the admissible future prefix is queued behind it so the playback worker can
continue without a main-thread scheduling bubble.
Interactive current work, explicit capacity pressure, semantic generation
rotation, shutdown, and the hard budget remain cancellation authorities.
During `Priming`, this permits cold isolated-demux/CPU Long-GOP setup to finish
inside the 1,500 ms transport hold on qualified reference media instead of
restarting every frame. Decode and queue timings remain startup-preroll
evidence and are excluded from steady-state access-mode latency budgets.
Presenting the priming-current output consumes its Frame Demand but does not end
`Priming`. The Preview candidate seam must clear current-pending state and keep
topping up future media even when a Viewer-only generation rotation made that
output stale; output freshness decides presentation, not media admission. Only
ordinary Playing/Recovering without demand uses the terminal no-demand path.
Before the Priming current demand is consumed, both shared preroll observation
and steady prefetch inspect existing future residency without admitting new
future work. This gives the first exact multi-input picture priority before
optional sources open decoder sessions or displace its already-decoded inputs.
Once current presentation consumes the demand, the preroll observation seam
maintains the bounded forward queue without waiting for another Viewer turn.
The execution snapshot carries a separate read-only Priming work deadline from
the same active Engine demand, bound to its epoch, quality and target. Consuming
presentation authority does not erase that horizon or renew it: expired
projections remain expired, and missing/expired horizons reject new Priming
work. Ordinary Playing prediction remains unchanged. Media residency alone
still cannot establish current or successor presentation readiness.

The realtime callback may only read/write preallocated lock-free or proven
bounded structures and atomics. It must not allocate, log, decode, access the
timeline, lock a contended mutex, perform filesystem I/O, or publish general
events.

Rendered, queued, submitted, and consumed sample positions are distinct. Only
consumed sample position can drive Audio Device Clock Master. Queue depth and
callback counters remain evidence.

## Scheduling and backpressure

- One active Playback current-demand identity per session; the same demand may
  own every media key in a multi-layer frame, while a newer demand atomically
  removes all older unstarted `Current/Playback` payloads across keys. An older
  in-flight execution is detached from publication authority before those
  queued siblings are removed, so queue pruning cannot invalidate the worker's
  demux/codec locality. It finishes cache-only unless the active demand later
  requests the exact same media key, generation, class, and resource scope; in
  that one case a reusable completion may atomically satisfy the new demand.
  Representation/generation rotation and stalled-demand expiration remain
  permanently detached and cannot use this same-generation demand rebound.
- Prefetch has a separately bounded budget and is discarded first.
- Worker completion polling has both count and wall-time budgets; its producer
  transport holds at most eight queued results plus one pending publisher per
  decode worker.
- Cancellation is cooperative, but publishing is guarded again by epoch and
  demand identity.
- Completion-transport backpressure remains interruptible by shutdown and
  decoder-residency revisions; a retired-family result is resolved
  non-reusable before its payload and worker-owned surface pool are released.
- Shutdown never joins a potentially stalled codec/device worker on the event
  thread.
- Cache/in-flight keys include access mode, source fingerprint, source time,
  dimensions, color contract, proxy policy, timeline revision, and relevant
  quality revision.

## Evidence and health

Playback Evidence is event-derived and versioned. Minimum events:

- session/state/epoch transition;
- exact Playback rate transition;
- Clock Master selection and handoff;
- single-frame Clock Master advancement and skipped intermediate frame targets;
- Frame Demand admitted/rejected/canceled;
- Frame Delivery terminal outcome;
- video deadline drop and stale presentation;
- quality recovery entry/step/exit;
- audio preroll, underrun, device loss/recovery;
- explicit degraded path or blocker.

Reports must include p50/p95/p99 queue/decode/render/delivery latency, dropped
and stale frames, consecutive pressure, effective preview scale, Clock Master
residency, uncertainty-inclusive handoff phase error, audio underruns,
per-master delivery phase error, cache budgets, and reason-code counts. Preview reports additionally include the fixed Playback and
NonPlayback worker execution-progress snapshots so an outstanding Broker lease
can be attributed to the exact media Adapter call without reading UI state or
parsing logs. A progress snapshot is diagnostic evidence only: quiescence still
requires the Broker lease to return and all native-output leases to retire.
Logging alone is not evidence.

`PlaybackEvidenceCollector` is the shared bounded Interface for production UI
and headless/perf Adapters. It consumes only Engine-created
`FrameDeliveryApplication`; callers cannot separately supply acceptance,
snapshot, consumed demand, or timestamp. Every fallible timestamp/phase calculation is
preflighted before collector mutation. Schema v8 retains exact signed rate
transitions and at most 4,096 detailed
events and a deterministic 4,096-sample whole-run reservoir per
latency/phase-error metric.
Each metric separately keeps its exact population count and exact all-run
maximum; p50/p95/p99 are explicitly reservoir estimates. Clock Master and
Transport State residency, single/multi-frame advancement and skipped-target
counts, delivery counts, superseded demand/seek totals, and underrun totals are
streaming aggregates and do not depend on retained detail.
Accepted non-Ready Delivery receipts take priority over ordinary events within
the same event capacity. The first such receipt survives ordinary traffic. If
non-Ready receipts fill the ring, the first and a bounded recent tail remain;
a one-slot ring retains only the first. Every discarded event remains counted.
Detailed-event eviction is expected bounded retention, remains reported, and is
not reclassified as observation loss. A gate may use the exact maximum, a
declared reservoir percentile, or aggregate counters, but cannot infer failure
merely because old diagnostic events were intentionally evicted.

Each terminal Delivery event binds its submitted epoch and quality revision,
exact consumed demand kind, and Engine transport state before and after the
application. Rejected authority keeps its original identity and has no consumed
demand kind. Each terminal Delivery event retains the signed nanosecond offset between its
actual completion observation and the consumed Engine demand's deadline, plus
the same-instant Clock Master, signed target phase error, uncertainty, and
conservative proven error. Negative offsets precede the deadline; zero is its
exact boundary. Untimed and rejected deliveries have no deadline offset, and
rejected authority cannot borrow the replacement demand's Clock evidence.
Late outcomes retain this detail without entering the accepted-presentable
phase percentiles. This distinguishes deadline expiry from Clock uncertainty
when investigating a rejected realtime picture. An already-visible artifact
may have preceded its later terminal observation; the offset alone does not
prove its physical visibility time. No Adapter supplies or recomputes this
evidence, and no old-schema compatibility path is maintained during Alpha.

For an accepted `Ready` or `Degraded` delivery, the exact target PTS and active
Clock phase use the same checked floor-nanosecond grid. Evidence records
`point_error = abs(phase - target)` and
`proven_error = point_error + uncertainty`, partitioned into Audio Device and
Synthetic summaries. Audio uncertainty includes its callback estimate plus age
since the last reliable observation; Synthetic uncertainty is zero within its
model. Presentable phase evidence is explicitly tri-state. A `Playing` or
`Recovering` delivery that should have a running Clock phase but lacks one
increments `unproven_presentable`. A Paused, Stopped, Ended, or otherwise
non-running still/seek delivery without a phase increments
`phase_not_applicable`; it does not contaminate the running-interval gate.
Nanosecond thresholds are compared before report quantization, and microsecond
reports use ceil, so 20,000,001 ns is 20,001 us and cannot pass a 20 ms gate.
The real Windows 4K playback gate declares a 20 ms whole-run P95 contract for
both Synthetic and Audio Device delivery phase, alongside independent zero
missed-opportunity, zero skipped-frame, and zero unproven-delivery invariants.
It reports exact maxima but does not treat one non-real-time OS preemption as
sustained cadence failure. Deterministic accelerated clock tests and the
Audio-Master handoff contract retain their stricter maximum-error assertions.

The accelerated headless continuity gate drives the public Engine and Evidence
Interfaces for 30 minutes of exact 48 kHz callback time against a 30000/1001
video grid. It completes current Frame Demands, injects one Audio Device to
Synthetic to Audio Device transition, and requires non-empty Audio Device phase
evidence, zero unproven or not-applicable delivery inside that continuous
interval, proven phase error within 20 ms, no underrun recovery, exact final
rational position, and fixed evidence residency despite more than 100,000
detailed-event evictions. This proves clock, demand, and bounded-aggregation
semantics; it does not prove CPAL hardware, codec/GPU throughput,
operating-system callback jitter, or reference-machine memory behavior.

`PreviewFrameStore<MK, M, VK, V, S>` is the Playback Module's payload-opaque CPU
storage and physical-allocation-ledger Interface. It owns decoded-media and
final Viewer residency, remembered terminal failures, and the explicitly pinned
current/stale Viewer raster. Adapters supply stable opaque keys, conservative
pre-work reservations, measured post-work charges, and an equality-comparable
Viewer presentation scope; the Module does not import media, renderer, UI, or
clock types. The generic standalone `PreviewFrameStoreConfig::default` is
96 optional media entries/640 MiB/four native resource units, one exact-current
demand grant of 16 entries/1 GiB/eight native resource units, 48 Viewer
entries/192 MiB, and 192 remembered failures. Those values are
fallback/reference defaults, not a fixed product budget.

Every admitted Broker attempt receives an independent move-only
`MediaWorkResourceLease`, including concurrent attempts for the same semantic
key. That lease follows the job through Broker queue, in-flight worker,
completion channel, and foreground result consumption. Replacement,
cancellation, queue rejection, stale completion, worker failure, or dropped
result releases only that physical attempt through RAII; no semantic-key
reconciliation may decrement the ledger. Successful Store admission validates
the measured charge and consumes the work lease into one cloneable
`MediaFrameResourceLease`. Store ownership and all external frame clones then
share one allocation identity until the last owner drops. The Adapter strips
lease/protection fields from the cached media payload itself, so Store-exclusive
ownership is observable and evictable. A late same-key completion preserves the
already resident allocation instead of replacing an object that a visual
candidate may still use.

The App therefore performs exact same-key/same-`MediaWorkReservationIntent`
rebinding before requesting this lease. Independent charging remains mandatory
for genuinely new attempts or a different demand scope; it is not permission
to double-charge an already queued or compatible in-flight producer.

Reservation accepts the complete
`MediaWorkReservationIntent::{Current(MediaWorkDemandId), Prefetch}` rather
than a priority plus optional identity, so a Current request without exact
working-set authority is unrepresentable. Admission separately reports
`RejectedCurrentDemandGrant` and `RejectedAggregateCapacity`. The first is
permanent for the unchanged exact Viewer closure. The second says only that
other physical ownership currently fills the aggregate ledger; the App may
project it as pending only when it can identify an admitted owner or lifecycle
transition that will publish a retry edge. Otherwise it is a typed aggregate
resource blocker.

Decoded-media policy has three distinct limits:

- the **optional residency limit** bounds trim-responsive Prefetch/cache
  entries, host bytes, and native resource units;
- the untrimmed **current-per-demand limit** bounds the unique allocations in
  one exact typed Viewer closure;
- the **aggregate hard limit** is the component-wise maximum of those two
  limits, not their sum, and bounds all Store, external, queued, in-flight, and
  unconsumed-completion ownership across every demand.

A Current completion that fits the aggregate and its exact demand but not the
optional LRU enters a bounded multi-key current-working-set overflow LRU. It is
not an unbounded oversize pin. `MediaFrameProtectionLease` counts each
allocation at most once for a demand even when the guard is cloned, and keeps
that input charged through asynchronous CPU-prefix, GPU candidate, and
presentation handoff. A seventeenth distinct input therefore cannot enter a
16-entry demand by multiplying guard clones, while multiple demand identities
cannot bypass the aggregate hard limit. Protection or measured-completion
refusal is a typed resource blocker; it must not be converted into a source
decode failure, remembered in terminal decode-failure state, or retried as an
`AlreadyResident` loop.

Production Window and Headless Preview always apply the current immutable App
resource decision. Before pressure trimming, the below-minimum, 8 GiB,
16 GiB, and 32 GiB-or-larger classes respectively receive media
entry/byte/native-unit limits of 24/96 MiB/4, 48/256 MiB/6,
96/640 MiB/8, and 128/1 GiB/12, plus Viewer entry/byte limits of
12/48 MiB, 24/96 MiB, 48/192 MiB, and 64/256 MiB. Unknown capacity uses the
conservative 8 GiB policy while remaining distinct evidence. Their exact-current
per-demand grants are respectively 4/256 MiB/4, 8/512 MiB/8,
16/1 GiB/16, and 24/2 GiB/24. Speculative and Aggressive pressure trim divides
only optional cache counts, bytes, and native units. It never reduces an
in-progress correctness grant or the 192-key failure bound.

The maximum temporal prefetch candidate depth is the Playback Engine's bounded
16-frame preroll contract. The requested count represents up to 250 ms at the
Sequence rate; exact Store byte, entry, and decoder-resource-unit admission may
shorten it. Native decode therefore remains bounded by its machine-class
surface-unit grant (eight on the Standard class), while a compact CPU-YUV
source can use a longer 60 fps prefix when its actual retained planes fit. The
Standard 640 MiB policy physically fits the current frame, all 16 compact 4K
10-bit 4:2:2 future frames, and the two steady decode reservations; the 250 ms
software-decode promise therefore does not collapse to roughly 150 ms solely
because each retained plane set is about 31.6 MiB. The App enforces this
physical decomposition: Priming may fill the entire temporal prefix, but steady
Running admits no more than two queued-plus-in-flight prefetch reservations
and tops them up as work completes. A
media reservation includes current linear-float pixels, encoded source pixels,
and the possible lazy working-frame allocation, so a deferred
color transform cannot silently grow beyond its admitted reservation. One
payload larger than its budget remains usable for the current delivery through
the bounded current-working-set overflow only when it fits both the exact-demand
and aggregate grants. A Prefetch that exceeds optional policy is discarded.
Before speculative scheduling, the Store projects typed entry/byte/resource
headroom after subtracting physical non-releasable ownership and treating each
Store-exclusive LRU allocation as releasable. Prefetch and preroll consume this
through one near-to-far future-media prefix planner. That planner retains a
short-lived clone of every accepted nearer resident allocation while it
recomputes headroom and transfers planned missing work into Broker ownership;
the clone's physical allocation lease makes that resident non-releasable for
the complete planning/admission transaction. Pending Broker work is already
charged and is not reserved a second time. A media-bearing frame advances the
available prefix only when its complete prepared visual dependency closure is
resident, pending, or admitted. At most one deterministically ordered partial
frontier may be warmed, and no farther frame may bypass it. Actual Store
admission remains authoritative.

The planner separates immutable future-frame lowering from physical admission.
One small bounded sliding window retains the canonical prepared media closure
and its fully lowered immutable decode keys, reservations, and hardware request
contract. Its identity includes the open Authoring Session and Author
Generation, root Sequence identity/revision, Effect Registry revision, runtime
scale, target extent, complete Program Color Context, Asset Library revision,
Proxy configuration, and the coherent device-scoped Renderer hardware-admission
observation. An identity change clears the complete window; lifecycle and
hardware-admission edges also clear it eagerly. Sequential playback therefore
evaluates and lowers at most the newly entered frame after the initial window
instead of rebuilding every overlapping frame (`N + window`, not
`N * window`). A seek may reuse only an exact frame under that complete
identity.

The cached value contains no resident/pending/failure observation, allocation
guard, Broker ownership, retry state, or resource headroom. Those facts are
re-read for every planner pass and remain authoritative. Proxy artifact
arrival has no independent durable revision; a retained future key is instead
bound to its complete immutable file fingerprint, revalidates that filesystem
revision during every planning turn, and has both bounded entry count and
bounded reuse. Revalidation uses a turn-local memo keyed only by physical path:
all retained frame contracts for the same file share one live observation
within that turn, while the next turn must open and observe the file again.
Partial observations never authorize reuse. The window exposes cumulative
production evidence for reusable hits, semantic evaluations, media lowerings,
identity invalidations, and live source-fingerprint observations so performance
claims cannot hide repeated filesystem work. It can remain a correct
original-source optimization miss or fail closed on object drift, while
current-frame source resolution remains fresh and can immediately select the
new proxy. It can never authorize pixels from an unproved replacement.

`PreviewFrameStoreConfig` is a persistent runtime policy, not merely a
construction default. `reconfigure` replaces media count, byte, and
native-resource-unit limits, Viewer count and byte limits, and failure
retention, then immediately
evicts Store-exclusive ordinary/overflow LRU allocations against the prospective
limits before installing the policy. Thus a transient trim cannot create a
false overcommit transition. External frames, live work, and protected
candidates are never revoked; if they make the new policy irreducible, aggregate
and per-demand overcommit state/events remain explicit until their real owners
drop. High-water marks begin a new policy epoch after that atomic trim. All
later admission uses the new limits until another configuration arrives.
`PreviewProductionRuntime` applies the same decision to Window and Headless
paths. A stronger decoder-residency trim is a separate operation and cannot be
approximated by a transient cache clear.

Diagnostics separately expose optional residency, current overflow, outstanding
work, protected ownership, physical aggregate/high-water, per-demand
high-water, both limits, admission rejections, and overcommit transitions.
Current media admission also retains its last exhaustive result, keeping
decoder-family retirement, aggregate physical capacity, and Scheduler/realtime
execution pressure distinct instead of collapsing them into generic Loading.
Qualification requires optional residency within trim policy, aggregate and
per-demand high-water within their own grants, no overcommit event, and no
outstanding work lease. Renderer-owned import tables, bridges, textures, and
presentation resources remain a separate Module and need their own evidence.
Native resource units are intentionally independent of host bytes: an FFmpeg
surface can reserve zero host pixels while still retaining a decoder pool.
Adapters charge one unit per retained native surface and zero for ordinary CPU
frames.

One retained native `AVFrame` may keep its decoder's complete hardware-surface
pool resident, so entry/byte/resource-unit limits are necessary but not a
transport-idle release boundary. Once transport is stopped, Broker
pending/queued/in-flight work is zero, the current intent is not pending, and a
final registered GPU Viewer output has been proved for the active Preview
generation, the Production Runtime clears Store-owned ordinary and
current-working-set overflow residency while preserving that Viewer output, its
stale-presentation pin, and terminal-failure memory. External frame/protection
leases remain charged until their holders retire. The release also advances the worker-owned decoder
residency revision; each worker clears its explicitly owned
`PreviewDecodeSessionContext` before returning to `Idle`. Acceptance polls the
worker stage, active-helper count, and launch-to-post-reap accounting rather
than sleeping for an assumed timeout. Together these two ownership releases let
the driver surface pool disappear without blanking the paused Viewer. Any
active or unresolved work makes the release fail closed.

The explicit idle boundary first removes the GPU Adapter's bounded staged
successor intents, then clears Frame Store media, and finally requests the
worker-owned decoder-family retirement. Waiting is observation-only: it cannot
call presentation again and accidentally re-admit the just-released media.
When a native output lease delays codec destruction, the worker publishes a
payload-free lifecycle revision after the physical Session is finally removed;
the waiter therefore observes completion without polling an unrelated state
authority. Closure requires every requested retirement acknowledgement, not
merely zero queued jobs.

The Headless lifecycle converges this condition in ownership order: establish
the exact stopped-frame Viewer output, retire its exact GPU submission and
move-only presentation/media-protection owners, wait for Preview
pending/queued/in-flight work to reach zero, then request decoder-residency
release and observe worker/session reap. Releasing before output establishment
or GPU retirement is an ordering error; weakening the release predicate is not
an allowed recovery. Qualification consumes the final settled Runtime snapshot:
its counters and high-water marks retain the continuous-window evidence, while
its instantaneous Broker, worker, and helper fields alone prove post-stress
ownership closure. A mid-window helper snapshot must never be relabeled as
post-stress lifecycle evidence.

Headless realtime validation waits against absolute monotonic deadlines. On
Windows it uses a thread-local high-resolution waitable timer for a bounded
1 ms poll after checking the shared Preview work revision; it does not depend
on the commonly 15.6 ms-quantized condition-variable timeout and does not
change the process-wide timer period. A raced work notification can therefore
add at most one poll interval, while deadline cadence remains precise enough
to enforce the half-frame presentation-phase contract. Other platforms retain
the same revision predicate and bounded wait Interface. The native-media
endurance probe advances Playback through the production absolute-`Instant`
clock seam at each scheduled frame boundary. Mixing synthetic duration steps
with renderer presentation timestamps from the host clock is invalid evidence
and must fail the same non-monotonic clock check as product Playback.

The concrete product Window coordinator and the Headless realtime validation
coordinator share one platform scheduling seam. During active playback, Windows
joins the MMCSS `Playback` task at critical relative priority, macOS applies
thread-local user-interactive pthread QoS, and Linux requests a bounded
per-thread nice improvement without moving the fallible UI/event loop into a
realtime scheduling class. Pause/Stop/End and owner destruction restore the
captured thread-local state. Activation failure is explicit (and fails the exact
native scheduling qualification profile); an unavailable privilege or unknown
platform enters stable `PortableFallback` for the current residency and retries
only after that residency ends. This seam does not elevate decode/analysis
workers, alter process priority, or change the system timer period, so resource
arbitration and bounded domain queues remain authoritative.

Before any owner starts, graphics executables call the same
`prepare_graphics_process` entry policy. On macOS this observes the public Mach
application role and assigns `TASK_DEFAULT_APPLICATION` only when it is
unspecified. Existing roles are retained; AppKit owns subsequent visibility
transitions. This process-lifetime admission is distinct from the thread-local
Playback guard and has no restore-to-unspecified operation. Libraries cannot
apply it from an already running session or an embedding worker. Native setter
failure and mismatched role readback are structured startup errors.

Apple's published [XNU task policy](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/task_policy.c)
limits application tasks without a role to legacy QoS, even when a pthread
requests user-interactive QoS. A disposable probe on the audit M4 observed
requested QoS 33 with base priority 31, then base priority 46 after the public
default-role admission. This is evidence of the process ceiling, not a bounded
wake guarantee or a stability qualification. No foreground role, realtime
thread class, Audio clock, deadline, workload quality or qualification threshold
is inferred from this policy. Fresh-process regression tests exercise native
role readback, idempotence, stable PID and preservation of an existing background
application role.

Each coordinator turn applies the newest coherent Audio Device callback
observation before advancing the video Clock and deriving a new Frame Demand.
This ordering is part of the Clock-Master contract: deriving the demand first
would charge callback age that was already resolved by a queued observation,
mint an artificially early deadline, and then retain it under the correct
no-deadline-renewal rule. The post-pump transport tick uses a newly sampled
monotonic instant and still runs after a pump error, because a fail-closed audio
event may already have handed authority continuously to Synthetic Clock.

The Headless coordinator keeps an accepted `Degraded` physical presentation
distinct from `Unavailable`. It remains non-Ready scheduling evidence, permits
normal successor preparation, and cannot be republished as Ready after its
ticket is consumed. A decode failure still fails closed. Device-recovery
observation pumps the paired coordinator rather than independently committing
an Audio clock between its intervals. The ignored
`playback_cpal_av_physical_default_device_roundtrip` test uses the same production
A/V owners while an external runner changes and restores the real CoreAudio
default. It requires video, real Metal, frozen retired callback evidence, the
original recovery deadline, full authored raster, and qualified consuming
closure; a successful device round trip alone does not pass its video contract.

During initial play and active seek recovery, the full video cold-start horizon
remains the gate for physical Audio activation and Audio Device Clock handoff.
The coordinator nevertheless keeps the inactive Audio generation filling while
that video gate is closed. Those preroll polls cannot publish a device-clock
observation or consume PCM, but they prevent independent video preparation from
leaving the Audio generation with no admitted work once the video gate opens.
The Headless coordinator publishes video-preroll readiness after each bounded
lookahead maintenance turn. The staging turn that makes the last media or cold
activation input ready can therefore release `Priming` immediately; it cannot
leave the Engine holding the earlier incomplete observation until the original
recovery deadline. Reobservation carries the unchanged active Priming demand
identity even after its terminal Ready delivery has consumed presentation
authority.
During Priming, when a distinct-source activation exists, Preview reserves and
retains its exact media dependency closure before pinning the near media prefix. The Frame
Store charges the actual entry, byte, and decoder-resource units, including
multi-layer activations. Priming's rolling scheduler services the immediate
frame and that activation but leaves remaining near admission to the preroll
owner. This prevents a saturated surface ring from alternately evicting the
completed cold frame and the last near frame; the reported preservable prefix
reflects the capacity left after the cold owner is fixed. Playing retains its
ordinary time-derived rolling window. Within that running window, the exact
immediate source continuation enters the Playback worker before any retained
cold-source top-up. Its complete physical closure must fit and transfer all
new requests into Broker ownership before farther activation can use remaining
capacity. A blocked nearest closure is a frontier even when the farther frame
needs fewer inputs; it cannot be bypassed by the separate cold-source plan.
An idle opposite worker can still open the cold source in parallel. If the
activation instead shares a worker with a different moving source in the
immediate closure, the nearest missing complete picture gets first claim on the
remaining bounded admissions. A resident immediate frame can cover the same
decoded source sample as its predecessor, so it does not prove that the next
physical sample is already available. Beyond that complete frontier, cold
preparation protects only the canonical source inputs belonging to the worker
that must open the new source. Missing farther inputs on an independent worker
cannot indefinitely defer that open. This source projection uses the same
canonical visual lowering and physical Frame Store admission; it is resource
coverage, never evidence that a complete picture is Ready.
The first-missing-picture plan retains the full closest picture and the full
candidate frontier through admission. Already-ready intermediate pictures on
other workers remain evictable Store entries; they cannot become an incidental
reservation against cold headroom. Selected source coverage independently
protects every source input needed while that worker opens the cold Session.
An entirely ready window needs only its closest full-picture guards in this
frontier plan. The ordinary complete-window planner keeps its full prefix guards.

The coverage duration is the finite upper bound of the existing observed
Playback Session open/replacement, reused-Session seek, and startup latency
buckets, divided by the Playback Engine's exact active-rate frame period,
rounded up with one additional presentation boundary. It remains within the
existing temporal ceiling. Unknown
cost, missing period, an open-ended latency bucket, or coverage beyond that
ceiling retains conservative complete-window protection. This prediction neither
renews a demand deadline nor guarantees that an unobserved future open meets it.
Only resident coverage permits a cold admission. The existing cold-activation
owner binds that coverage to the actual admitted Broker work keys. Before new
rolling admission, it reconciles the Broker's active ownership, including canceled
in-flight leases until their worker return. Completed cold inputs are retained
before coverage is released; those inputs survive until the complete cold picture
becomes resident, the activation expires, or decoded residency is trimmed.
An independently admitted later input extends the same preparation and cannot
discard an earlier worker's still-needed coverage. Near coverage ends when its
physical work returns, not when the entire far picture finally becomes Ready.
Preparation guards are reported separately and cannot publish cold readiness.
If the remaining Broker grant cannot admit the complete cold picture, covered
preparation may admit one canonical decode request for a distinct new moving
source. A restart of an already-active source cannot require an extra slot
before that cold Session can open. This is source work, not a partial picture:
the rejected full-picture preservable/Ready counts stay zero, and the entire
activation closure must subsequently become resident before cold readiness.
The same actual Store reservation, worker affinity and Broker lease apply;
no virtual capacity or additional queue is created.

Cold-plan pixel guards are dropped before planning the nearer work. All plans
use actual Frame Store and Broker ownership; an unadmitted cold proposal cannot
spend headroom. Deducting such a proposal could reject a nearer complete picture
that fits the remaining grant and then reject cold work at that same frontier,
leaving no producer to make progress. Shared and already-owned keys are charged
once. Cold work is replanned against remaining actual capacity, and only an
actual admitted cold request can retain its preparation guards.
The next missing rolling picture retains one admission frontier for both queue
slots and physical entry, byte and decoder-resource grants. One spare slot or
physical entry cannot go to a smaller far closure when that nearer picture needs
two. A failure to fit previously planned near requests also closes this frontier;
the scheduler cannot mistake physical refusal for an
unblocked prefix and then admit the smaller cold plan independently.
On a single-worker topology, opposite logical lanes share the same actual owner.
These rules avoid placing a long source open ahead of the current source's next decode
without changing worker affinity, physical grants, quality or Priming order.
A retained cold-activation owner survives
crossing into the ordinary rolling window; only reaching its exact Timeline
coordinate, leaving the bounded horizon, or rotating the semantic execution
identity releases it. The target therefore cannot slide forward one frame per
clock tick and reopen the same physical source ahead of current-source work.
The future-media owner also retains a bounded exact-source-to-worker map. The
initial moving source defaults to Playback. Further unbound moving sources
alternate between the two existing moving-source lanes when the topology is
parallel; a single-worker topology retains the primary logical lane. Static
sources use their existing receiver and do not consume a moving-source placement.
An existing source lookup never advances the placement cursor or moves its
worker-local decoder Session. Each new cold activation uses the opposite
worker from an already-owned persistent source or the same placement cursor.
That decision uses the activation's complete immutable physical closure,
including resident/pending layers; the missing-request subset alone would
omit a persistent layer precisely when it was already ready and could send a
far cold open onto its active worker. Only newly missing sources are assigned,
and all missing requests in that activation inherit the chosen owner. The map
uses the immutable physical decode-source contract, not an authored clip or
Asset alias. Lookahead's initial binding and author, output, proxy, or admission
plan invalidation clear semantic lowerings and cold pixel guards without
discarding compatible worker-local source ownership. A physical Runtime/session
retirement clears both; bounded LRU eviction still limits the source map.
An in-family frame/cache trim releases the cold-activation payload owner but
preserves this map and the immutable lowering plan; decoded-frame residency is
not Session ownership. While Priming, observing a retained activation memo
without its payload immediately reacquires the exact Broker/Frame Store closure
before the near-prefix planner can spend the bounded speculative slots. Full
project/lifecycle invalidation still clears both.
The shared `video_preroll` entry synchronizes the sampled transport family and
Playback Epoch before it admits or retains any of these payloads. Preroll may be
the first Preview call after play or recovery, so deferring that lifecycle edge
to a later GPU candidate would immediately retire the owner preroll just built.
Cache-pressure recovery seals Critical and restored Nominal decisions in order.
Its later exact-picture observation accepts a newer decision revision because
stopping and resuming Playback changes real execution demand; it still requires
Nominal/None policy, monotonic Preview application, and unchanged cumulative
GPU, fatal, and Export failure counters.
This makes the surface retained at an edit and the decoder Session needed after
the edit part of one lifecycle.

A controlled resource-recovery operation may explicitly reissue only the exact
current timed demand when that operation invalidated the representation needed
to satisfy it. The Engine preserves epoch, target, current quality revision,
transport state, and Clock Master, retires every old ticket through a fresh
demand sequence, and uses the operation's already-bounded absolute deadline. If
the preceding terminal presentation selected a new adaptive quality, this seam
may issue that current revision only when the old exact demand is the recorded
terminal owner. Stopped, paused, ended, blocked, mismatched-current, and
non-future requests fail atomically. Ordinary clock handoff and automatic
quality recovery continue to retain the earliest current-frame deadline.

The Headless realtime coordinator uses that same explicit seam once when a
current decode or presentation candidate crosses its terminal deadline before
the Audio Device clock can advance. The retry keeps the exact epoch and frame,
issues a fresh demand sequence, and is bounded by the smaller of the outer
interval deadline and one late-presentation-grace interval. A second terminal
rejection fails the interval. This lets an isolated decoder jitter complete
through the declared recovery path while preventing deadline renewal loops or
multi-frame clock stalls.

Realtime candidate, successor, and lookahead loops expose bounded aggregate
stage timings and terminal diagnostics. Each interval records the Playback
Engine's frame period from its bound rational grid and active signed rate,
rounded up once to a nanosecond. Stage durations are compared at nanosecond
precision against that recorded period, not against a fixed nominal frame
rate or the microsecond display value. The period is a diagnostic budget;
Frame Demand deadlines and Clock Master observations remain the execution
authority. Before any interval is observed, its period is absent rather than
fabricated. They do not emit one log record per
poll: synchronous stderr/file collectors can otherwise become part of the
presentation critical path and fabricate the clock displacement that the
qualification is intended to measure.

Long-run acceptance telemetry obeys the same realtime boundary. Native
product-process-tree memory samples are captured by a dedicated evidence
worker on a fixed monotonic cadence. Completed results are drained without
blocking and paired with read-only owner snapshots while transport continues.
Transport advancement, audio pumping, Preview result draining, Viewer submission,
and Reference Output therefore never execute Tool Help enumeration or per-process
memory queries inline. The general campaign coordinator uses the same rule and
pumps the active runtime in bounded quanta while its phase-scoped native probe is
in flight. A terminal probe may block only after realtime playback and GPU
ownership have been consumed.

The worker/session retirement boundary owns codec, DPB, hardware-frames context,
and native surface-pool destruction; it does not own the physical decoder
device. `mondrian-media` retains one immutable FFmpeg `AVHWDeviceContext` per
backend/renderer-adapter key and gives every unopened codec an independent
`AVBufferRef`. This avoids a playback-to-paused-exact race with driver device
teardown while preserving mutually exclusive Playback/Interactive frame-pool
residency. Device loss must later invalidate that exact cache key and create a
new device generation; it must never mutate the retained device in place.

GPU output publication and Broker lease retirement are separate observable
events. Publication may therefore attempt this release while the worker lease
is still completing. Before a stopped Preview binds a different generation,
the Production Runtime retries the release while the previous output is still
exact and can prove that its decoded sources are no longer needed. Typed
transport synchronization performs the same retry before retiring a
stopped-to-stopped discontinuity, because that retirement otherwise
invalidates the proof before Viewer generation binding runs. A play/pause
family transition, or any discontinuity without an exact output, only cancels
obsolete work and retains independently reusable CPU media frames. This is the
last safe point: after rotation the retained output is stale by definition and
must not authorize source-residency decisions. The retry remains non-blocking
and fail-closed when any old work is actually still queued or in flight. Once
an active candidate is denied by this retirement barrier, the Runtime records
its exact access family and rechecks the barrier before consuming one retry
edge. A final worker acknowledgement that races ahead of waiter registration
therefore remains actionable; an acknowledgement without a denied candidate
does not manufacture work. Once the source lease is released, a compatible Interactive decoder may apply the
current seek/flush policy for the new generation only when its packet-source
execution family also matches; decoder reuse does not grant the old media frame
publication authority or make canceled partial output cacheable.

GPU-resident scrub and exact Still decode share a resource-governed Interactive
Session set. Each
native output carries a lease through the Frame Store and renderer source copy;
the session is ineligible for seek/flush until the final clone retires. While it
is leased, the worker remains at a cancellable `OutputLease` backpressure point
and records `output_lease_wait_us` when every slot admitted by the current-media
resource-unit grant is leased, rather than opening an uncharged surface pool or
blocking inside the codec. This bounds discontinuous decoder residency without
assuming that generation count, elapsed time, cache eviction, or
`avcodec_flush_buffers` alone proves downstream surface release. The access
mode still selects independent scrub versus exact precision and seek policy on
every request; session sharing does not relax exact-Still correctness.
A released session may cross from Scrub to exact only when its packet-source
execution family, conservative source revision, and codec/output contract also
match. Production Scrub and exact use the same reusable isolated demux
family. The worker still waits for the final output lease before seek/flush,
and a successful exact request alone does not authorize destruction of a
healthy codec/DPB/frames context. Teardown occurs for a changed contract,
poisoned helper, residency-family retirement, idle retirement, or shutdown.
This preserves bounded native surface pools for admitted multilayer candidates
without opening an uncharged pool while older outputs are leased. The immutable device cache and bounded seek
index survive mutable-session retirement because neither owns codec continuity
or decoder surfaces.

The Frame Store release above is necessary but not sufficient for native video.
The renderer's platform bridge temporarily retains the imported source resource
through its GPU copy. That command-lifetime lease is governed by the bridge's
completion primitive, not by Preview generation, cache membership,
decoder-session lifetime, or visibility of the final Viewer texture. Headless
presentation retires completed source leases after its completion wait and
again immediately after consuming the completed candidate owner, because that
owner itself may have held the last source clone during the first retirement
attempt. The Window presentation loop retries the same non-blocking retirement
before every candidate request. A completed Headless output is invalid evidence
if the renderer's current retained-source count is nonzero after explicit
release. This keeps the independently copied Viewer output and reusable
renderer bridge resources resident while returning decoder surfaces early
enough for the next exact seek.

The exact-output shortcut is generation-safe rather than cache-presence based.
The Preview generation includes Sequence identity/revision, Project Author
Generation, playback epoch or stopped frame, output extent, seek intent, the
exact resolved Project engine plus Sequence Program Color Context, effective
display color identity, and display-contract generation. Process-global OCIO
reload generation is operational evidence and is not part of semantic output
equality. `PreviewExecutionCoordinator` records which generation proved the
registered output. A generation rotation retains the old output only as stale;
only full output-key resolution or a newly registered presentation promotes it
to exact. Repeated stopped-Viewer queries may therefore reuse the already
proved output after media release, while any authoring, display, color-config,
seek, or transport discontinuity must re-evaluate and cannot revive stale
media semantics.

Regression coverage for play/pause generation rollover establishes a paused
transport at an exact frame and pins a Standard machine-resource profile
before sampling the evaluation working set. A Stopped-to-Playing action
intentionally restarts at frame zero, while a conservative realtime resource
decision intentionally lowers the runtime Preview scale; both are semantic
picture changes and must not be used as evidence that scheduling generation
alone preserves a frame evaluation. Transport actions in this coverage must
succeed explicitly; an ignored action failure is not a valid cache-reuse
observation.

`app::preview_frame_store::PreviewFrameStoreAdapter` is the sole Frame Store
policy Adapter inside the Preview Production Runtime. It computes exact
`MediaPreviewFrame` host-byte/native-resource reservations, admits the validated
UI-independent `PreviewRasterFrame` by its exact encoded byte size, and
constructs the `(SequenceId, width, height)` presentation scope. All residency
and failure state lives in the playback-owned Module. Decoded media with absent
or incomplete source revision evidence is never admitted. Entry count, host
bytes, and decoder-resource units remain independent budgets; the prefetch
window consumes those budgets but does not define or inflate them. The Store
offers an atomic speculative batch reservation for one complete frame
dependency closure. It evicts releasable Store-only LRU ownership first, then
publishes one independently owned lease per request only when the complete
entry/byte/decoder-unit aggregate fits. A multi-layer native cold activation
uses that complete batch for picture work. Covered cold-source preparation
instead owns one exact decode reservation under the same aggregate limits;
it cannot publish complete-picture readiness or reserve unadmitted inputs.
Resident cold dependencies remain guarded while later activation work owns its
real Broker leases, including an already-active source restart after cold open.
Current admission retains completed inputs belonging to that same exact Demand
while reserving or inserting its other inputs. Recycling one input to make room
for another would prevent the complete picture from ever becoming Ready. Both
reclamation boundaries use the existing allocation ledger's Demand identity;
the existing hard aggregate and per-Demand grants remain unchanged. Independent
old consumers remain charged. A different Demand or ordinary policy trimming
can reclaim Store-only old inputs normally, so this is no permanent pin.
The Store never contains a Widget payload. `app::preview_raster_frame` owns RGBA8 validation, encoded color
identity, stable presentation-resource naming, and the CPU raster output
contract. The Window presentation Adapter alone maps that value to
`ViewerFrameImage`, reusing the same `Arc<[u8]>`; a headless Adapter can consume
the application contract directly and must instantiate the same Store Interface
rather than reproduce cache policy.

Viewer execution has exactly one renderer-owned Interface and Implementation.
`ViewerGpuExecutionRequest` supplies working-space layers, the exact output
boundary, crop, output extent, and optional proven calibration;
`ViewerGpuExecutionRuntime` owns native import, input transforms, compositing,
spatial processing, output transformation, calibration, and renderer resource
lifetime. App preview planning produces `ViewerGpuExecutionLayer` directly.
There are no App-named compatibility aliases or App-local execution wrapper.
The Window Adapter separately owns only UI texture registration and published
presentation identity. The UI-independent App Headless Adapter owns the real
no-Surface device, full-frame spatial request, asynchronous submission
lifecycle, and exact completion observation; it cannot import Widget geometry
or Window publication contracts. Both Adapters call the renderer Interface
directly.

The product policy gives the 8 GiB and 16 GiB classes pressure-stable Viewer
active grants of 768 MiB/64 textures and 2 GiB/96 textures respectively. A
pure policy assertion proves both grants cover the renderer's conservative
steady-state identity path for UHD P010 Main10 input, Float16 Program Output,
and the capacity-one current-output replacement reserve. This is a correctness
floor, not an 8 GiB realtime-4K promise; monitor conversion, calibration,
scopes, transitions, spatial filtering, and non-identity Effects enter their
larger explicit working-set contracts and may require quality/proxy fallback.
On Linux Vulkan, the active Device generation additionally reports its physical
device-local heap capacity to the same App resource coordinator before Viewer
work. That coordinator reserves five eighths for decoder, display, driver,
pipeline, allocator, and other non-Viewer residency; it grants the Viewer five
sixteenths for the active closure and one sixteenth for idle reuse. Devices
below 3 GiB request Half runtime Preview resolution and devices below 2 GiB
request Quarter without changing Float32 working semantics. An unavailable
capacity observation remains explicit and receives the conservative Half-scale,
384 MiB active policy. Window and Headless validation use the same observation
and decision path, including device reopen.

Frame-scoped renderer resources clear through one Interface while pipelines and
device capability state remain resident. On device/display invalidation, the
Window Adapter first unregisters its external texture and then resets renderer
execution resources. For an ordinary complete-GPU Viewer candidate, Window
completion still means registration plus ordered queue submission, not a GPU
fence or surface present; Headless uses the same queue-ordered usability rule
and retains the submitted owner until its later callback. A heterogeneous
candidate is stricter because its visual Broker lease is still active: Window
and Headless publication both wait for the exact queue-completion callback and
completed-batch validation. A Headless completion deadline revokes publication
authority without releasing the submitted owner; the capacity-one lifecycle
quarantines it until the exact late callback retires its frame and
media-protection leases. Headless Preview state retains only cloneable semantic
output metadata; the Adapter alone owns the move-only presentation lease.
The execution record also binds frame-resource turnover to that same Adapter
submission assertion. The next record may reuse exact-contract intermediate
textures from the preceding frame only after `Queue::submit` has been asserted;
an unsubmitted predecessor fails closed. Unused turnover resources settle
through the existing idle limits at the end of the synchronous record scope,
including error and unwind paths. Detached presentation leases return through
their generation-checked path and never enter ordered turnover. This preserves
the active working-set grant without converting the smaller idle grant into a
second residency budget.
The first exact-contract miss drops every unmatched turnover predecessor before
allocating the new texture. Quality or source-extent changes therefore cannot
retain any optional part of the old working set while building the new one.
An all-matching steady-state successor still reuses the complete submitted set.
Before a Headless completed-candidate receipt records zero native decoder
residency, the Adapter also consumes the already-released platform owner under
that same absolute completion deadline. This wait does not close native import
admission. Timeout reports the remaining owner count and fails the candidate;
only consuming Viewer retirement closes admission and joins the release worker.
Successful ordinary publication moves that lease synchronously from the
submission owner to the shared current physical slot, while heterogeneous publication
moves it only after callback/Broker validation. `Current` and queued-Ready reuse
requires the exact semantic key and unique submission resource key on both
sides. Timeout, cancellation, and late completion may clear Preview metadata
only after exact submission identity removed that same physical artifact;
same-semantic replacement is never clear authority. Accepted Transparent and
CPU Raster presentation clear both physical GPU slots in the same publication
commit. Once a presentable publication has consumed its Frame Demand, later
Headless probes may observe the already-published output without inventing a
replacement ticket, but only through a read-only predicate that requires both
the active Preview generation and the Adapter's unique physical resource key.
This observation cannot reactivate a stale generation, schedule work, or run a
publication callback; every new artifact still requires preflight and the
exact pending ticket. A later callback that proves only a stale, released, or terminal GPU
artifact must explicitly reopen one reconciliation of the current Headless
consumer intent; it cannot preserve an `Attempted` binding as though that
artifact had satisfied the current output, and it cannot relabel the artifact
`Ready`. Aggregate media pressure is transient only while the Scheduler or
worker Broker still exposes queued, executing, or completed-but-unconsumed work
that will publish a retry edge. The Runtime records one generation-scoped
current-candidate waiter and consumes it on either a result that releases
physical work ownership or settlement of every observable Scheduler/Broker
owner (including queued cancellation); this preserves exactly one
reconciliation edge even if generic candidate-pending state retired
concurrently. A background or canceled completion with no such waiter cannot
retry an unrelated pending Viewer intent; presentation-current results use
their `visible_change` edge, and exact reused work uses the separate binding
below. An external lease with no observable owner remains a typed
Blocked result rather than an unbounded Pending state. Rebinding required media
to existing queued or in-flight work uses a separate exact waiter set keyed by
media identity and the complete generation/class/resource-scope/demand
binding. A Timeline candidate may request multiple media inputs, so this is not
a single global bit. Broker state is the level predicate: unrelated work cannot
keep a waiter alive, and an orphaned pending binding is not an execution owner.
The Frame Work Broker enforces the stronger invariant under its lifecycle lock:
every retained pending binding has at least one exact queued payload or
compatible in-flight lease. Completion, failure, and abandonment remove the
last owner and its binding atomically, but preserve the binding when a real
queued/in-flight fallback exists.
If candidate-local Prefetch planning cancels or supersedes a rebound owner after
Timeline evaluation, the Runtime publishes a payload-free work revision while
retaining the waiter; the next ordinary completion poll consumes it into one
candidate-retry request. That request is level-triggered until Window or
Headless actually enters candidate evaluation and acknowledges it; merely
polling work cannot lose retry authority during a same-turn Transport change.
Generation rotation, invalidation, and transport retirement clear all such
waiters and retained requests. A display-only generation rotation may rebind
queued Playback media work only while its output dimensions remain identical.
Adaptive-scale rotation prunes old-size queued keys so the bounded window can
admit Half/Quarter work; the worker-local decoder Session remains reusable and
rebinds only its output materialization geometry. Headless otherwise claims no
UI publication.

A terminal delivery that changes the adaptive scale does not publish a second
demand for the coordinate that just completed. Its presentation deadline is
already spent, and a presentable Ready/Degraded picture remains the physical
current output. The new quality revision applies when the Clock Master advances
to the next coordinate, which then receives one freshly computed demand. A
clock-superseded coordinate still publishes its new current demand immediately;
there was no terminal presentation to retain.
Subframe clock observations between the terminal delivery and that boundary
also preserve the consumed demand identity. They cannot reinterpret the new
quality revision as authority to rerender the already-presented coordinate.

The realtime coordinator retains the exact completed demand as the interval's
physical presentation fact before consulting the newly selected Preview
generation. A scale transition can make the just-presented output stale for
future reuse, but it cannot erase the Ready/Degraded presentation that already
closed the sampled coordinate. Cache or device recovery may close its bounded
exact-picture opportunity while Playback remains `Recovering`; later clock
coordinates, rather than repeated presentations of the same picture, supply the
healthy-delivery window used to return to `Playing`.
Device-scoped Renderer native decode admission is consumed by both Adapters and
remains separate from media
decode capability probes.

## Required invariants

1. Exactly one Clock Master is authoritative in Playing/Recovering.
2. Forward `1x` published timeline time never moves backward.
3. Old epoch/revision results never become visible or audible.
4. A demand has at most one accepted terminal delivery.
5. Pause/Stop/Seek/UI close never wait for decode, GPU, or audio workers.
6. Late video cannot pause Audio/Synthetic Master during stable playback.
7. Priming is bounded and has an explicit timeout outcome.
8. Automatic recovery may change only temporary preview resolution.
   One quality revision must observe either a non-canceled terminal execution
   attempt or one complete pressure window of clock-superseded demands before
   another resolution change. The latter is bounded evidence that the new
   representation produced no current frame in its useful interval; waiting
   indefinitely for a stale terminal result would deadlock recovery. A timely
   first result clears pressure accumulated while the new spatial work was
   materializing.
   Explicit resource reconstruction may reissue the same current picture only
   under its caller-owned bounded recovery deadline; it cannot alter transport
   identity, coordinate, current quality, or Clock Master.
9. Blocked color/capability paths cannot be relabeled as ordinary buffering.
10. Preview and export retain identical timeline/effect/color interpretation;
    only realtime scheduling, resolution, and presentation may differ.

## Verification

### Deterministic contract tests

- all legal and illegal state transitions;
- epoch invalidation across seek/project/timeline revision;
- fake Audio/Synthetic clocks including jitter and backward observations;
- device loss continuity and Synthetic → Audio controlled handoff;
- 19,999,999/20,000,000/20,000,001 ns phase thresholds, callback uncertainty,
  59.94 target lowering, arithmetic overflow, and transactional rejection;
- priming timeout, late frames, stale frame, recovery hysteresis;
- no automatic proxy/color/project mutation;
- rational frame/sample conversion at 23.976/24/25/29.97/50/59.94;
- end, loop, zero-duration, empty sequence, and very short clip behavior.

### Integration tests

- fake decode/presentation/audio adapters through the same production Interface;
- slow Long-GOP decode with responsive pause/seek/close;
- worker completion after cancellation cannot publish;
- device loss during Priming, Playing, Recovering, Paused, and shutdown;
- GPU/import blocker remains distinct from decode lateness;
- preview resolution recovery preserves exact color/timeline semantics;
- real-media pause/seek/resume runs cross-region and latest-wins seeks while
  Paused, then requires one resumed epoch, positive forward displacement, and
  an exact `Ready` presentation at every planned realtime observation.

### Reference-machine gates

- 30 minutes continuous playback with non-empty Audio Device phase evidence,
  zero running-interval unproven presentable delivery, and maximum
  uncertainty-inclusive phase error ≤20 ms while Audio Master is valid. The
  gate terminates only after both authoritative Playback Evidence duration and
  the active physical callback duration reach 30 minutes; nominal frame-loop
  count cannot substitute for either duration. A 30-second absolute wall-clock
  extension bounds qualification failure without granting missing evidence;
- paused/still seek deliveries retain `phase_not_applicable` diagnostics without
  failing the running-interval phase gate;
- injected device loss: timeline discontinuity ≤1 ms at Synthetic handoff, no
  backward time, controls remain responsive;
- recovery handoff produces bounded phase evidence and no visible timeline jump;
- 100 cross-region seeks with latest epoch only;
- sustained 4K/Long-GOP pressure reaches bounded native process-tree memory
  (`product_process_tree_private_commit_v2` on Windows,
  `linux_product_process_tree_anonymous_resident_v1` on Linux or
  `macos_product_process_tree_physical_footprint_v1` on macOS) and reports
  drops. Every cadence sample covers the App
  plus demux/FFmpeg descendants with complete scope/count/inventory evidence,
  so current-process-only data fails closed;
- every planned Headless observation advances the complete execution-resource
  cycle before GPU completion, Prepared Successor, or exact-current reuse can
  return; fewer resource-policy applications than planned observations fails
  closed even when all frames were otherwise presented;
- Golden/Stress Project runs use real media and structured evidence.

### Preview queue admission owner and receiver construction

The Preview Runtime retains the single admission-closing media job sender from
unpublished construction through consuming shutdown. Starting a native worker or
building a deterministic workerless test adapter obtains only a receiver from
`MediaPreviewScheduler::job_receiver`; this operation does not manufacture a
second sender whose Drop could close the shared broker. Dropping the real sender
still closes admission and wakes receivers. A regression exercises receiver
acquisition and disposal while the original sender remains usable, followed by
actual sender retirement and rejected subsequent work. Production worker-health
and packaged-worker admission checks remain mandatory.

Headless A/V terminal observation uses the same candidate-retry predicate as
ordinary realtime intervals: a satisfied current binding is not reevaluated
merely because Audio is still joining. Distant lookahead starts only after the
immediate successor has retained a prepared closure. Initial A/V startup fills
the bounded CPU-complete horizon before AudioDevice begins consuming the
timeline; this keeps the first cold YUV upload outside the first presentation
interval. Once AudioDevice owns time, a frame boundary promotes the prepared
picture and replenishes only the exact immediate successor. It retains and
prunes the existing distant horizon without synchronously evaluating a missing
far-future frame: measured 4K layer preparation can exceed one picture period,
so that work has no authority to delay the next device-clock observation. The
cold horizon still supplies headroom while steady immediate-successor residency
converges. Priming retains the existing bounded
media-prefix admission. After a Ready publication, the Headless coordinator releases only the exact completed CPU
evaluation reuse entry, and only once the physical output matches, no submission
remains in flight, and the GPU generation is healthy. Queue publication alone
never performs that release. Neither deadlines nor residency limits change.

An immediate-successor or farther-lookahead candidate owns only its exact
ticketless frame. It does not recursively schedule the ordinary future-media
window after Timeline evaluation. The visible current/priming execution turn is
the sole recurring prefetch owner, so future source discovery and source
revalidation cannot run on the realtime coordinator while it is preparing a
successor. Exact speculative media needed by that successor still enters the
bounded Prefetch lane through Timeline evaluation.

Promoting a physically prepared successor is still a visible current execution
turn. Before it returns the promoted output, it replenishes the same bounded
future-media queue and performs the bounded canonical activation query. The
query is logarithmic in the two-second range and does not lower every
intervening frame on the AudioDevice coordinator. Playing with
an already exact current output does the same. Lookahead and successor requests
cannot promote the immediate-successor slot, so ticketless work cannot acquire
this recurring authority.

A consuming GPU completion that reports a terminal Frame Delivery returns that
terminal status from the same candidate call. Completion-owner draining cannot
recursively execute another candidate first: once Late, Blocked, Canceled, or
Failed consumes the demand, a late exact physical artifact is retained only as
stale evidence and cannot be reclassified as Ready.

At a device-clock boundary, the Headless adapter samples the complete semantic
key and cloneable artifact identity of the physical output that is already
visible. If a CPU-staged current candidate later resolves to that exact key and
the same physical lease is still current, the Preview coordinator revalidates
the retained output under the new generation and consumes the demand with the
sampled visibility time. No replacement GPU submission is created. A different
plan key, execution nonce, physical artifact, seek epoch, quality revision, or
frame intent continues through terminal preflight and ordinary publication.
When accepting that frame advances the adaptive quality revision, the satisfied
binding remains current only for the same epoch, frame and quality revision,
provided no replacement demand exists. An already accepted physical picture may
remain visible during Recovering and remain historical presentation evidence,
but it cannot satisfy a newer quality revision. The newer intent must reconcile
through the existing candidate path; retaining visibility does not invent a
second same-frame delivery receipt.
An exact prepared successor also carries its queue-ordered availability across
the device-clock boundary. The Headless adapter passes that boundary timestamp
into the pointer-only semantic and physical slot promotion, validates the exact
prepared key and artifact, and then completes the demand against that prior
publication time. A replacement without prepared publication proof still runs
terminal preflight at the actual submission or promotion attempt.
After a replacement passes preflight, its resolved output key also bounds
prepared physical residency. A successor promoted into semantic current but
rejected by Playback must not remain physically prepared solely because the
previous semantic current key still names it. Retire that obsolete off-screen
lease before recording the replacement, retaining the actual visible output,
any still-relevant preparation, and every submitted completion owner.

Non-playback lane eligibility diagnostics are produced under the Frame Work
Broker's state lock using the same current failover, prefetch borrowing and
worker-affinity predicates as dequeue. The App projects that count directly;
adding all queued prefetch to interactive and still counts would claim work is
eligible even when no current Playback execution permits borrowing.

Preview decode admission diagnostics count accepted Broker submissions or exact
queued/in-flight reuse. Projecting a deadline alone does not count a decode:
requests deferred under sustained execution pressure retain their skip evidence.

### Window presentation carrier ownership

The Window requests `ExternalGpu` from the same production Preview arbitration
Module used by CPU consumers. While that carrier owns the attempt, a paused-frame
CPU raster cache hit or inline CPU composite cannot consume its presentation
ticket before the GPU texture is registered. Explicit bounded CPU fallback admits
the canonical raster result through the existing runtime and ticket; it does not
create another Timeline, color interpretation, or presentation authority. This
also prevents a warm CPU cache from stranding paused Linux Viewer GPU output in
`LostAuthority` before Surface/device recovery can present its original picture.

After a Window/Surface replacement installs its candidate and retires the old
carrier, the same Playback Engine renews a persistent still demand with a fresh
sequence identity. Epoch, frame, quality and transport state stay unchanged;
old in-flight and already-consumed tickets cannot publish into the replacement.
Both ordinary native-window replacement and device-reopen validation use this
production seam. Timed Playback demands are left untouched, and the Window's
original construction/recovery deadline is not extended.

After the current priming picture consumes its ticket, the Window continues the
existing exact ticketless successor preparation lane. That work retains only a
prepared physical output and cannot republish the consumed current ticket. The
Window selects this lane only when no current demand is pending and the canonical
Preview snapshot supplies a successor. Pending current work still passes its
ordinary deadline preflight; priming budgets and readiness requirements do not
change. Otherwise the Window and Engine would wait on each other: the Window
would stop at the consumed current ticket while priming waited for its successor.

A media result that releases an exact retained evaluation wait emits one candidate
retry edge, including ticketless successor waits. Unrelated prefetch completions
and invalidation of ready cache entries alone do not request a repaint. The same
working-set dependency removal supplies that fact; there is no second wait list.
The Window also captures its tick instant after pumping the native audio output:
the pump may reanchor the App timestamp mapping at a later callback capture point,
so a pre-pump instant would be an invalid backwards observation. Raw device counter
and anchor checks remain in the Playback Engine and are not clamped by the Window.

Widget `Loading` feedback never suppresses Window GPU candidate preparation.
It is a payload-free projection and can lag a completed media dependency or a
ready transparent picture. The production evaluation working set already deduplicates
pending exact work; only its real dependency owners, resource admission, and the
Playback presentation ticket may block an attempt. This prevents the display model
from becoming a second Preview work authority or stranding a ready successor.

Window refresh observes the Engine frame before the audio pump and after the tick
under one AppState borrow. An accepted device observation can move the Engine
frame and issue its demand before `tick` runs, so `tick.frames_advanced == 0` does
not prove the full turn was unchanged. The Window reports and repaints the actual
owner transition, without advancing time itself or issuing replacement demands.

Spatial Viewer layout replacement follows the same retirement seam as native
Window replacement. Before current-ticket preflight or in-flight capacity checks,
the Window revokes the prior geometry's output and quarantines its submissions,
then asks the existing Engine to renew a persistent still ticket. Unchanged
geometry does nothing; initial geometry does not renew a ticket, and timed
Playback deadlines remain unchanged. A consumed paused ticket can therefore not
strand a resized Viewer behind the preflight that it needs to replace.

Preview scheduling-generation replacement retires cached producer waits together
with queued work. A canceled job that never started cannot send a completion to
invalidate its old evaluation wait. Keeping that wait across pause, seek, or
representation replacement would strand a later ticketless successor behind a
nonexistent producer. Ordinary generation changes retain Ready semantic
evaluations; a surviving physical job is rebound through the same scheduler when
the new generation resolves its dependencies. Full transport or device work
retirement also drops evaluation reuse owners that actually retain media residency,
including CPU evaluations carrying old Current protection leases. Resource-free
semantic evaluations remain reusable. Decoded Frame Store entries remain reusable
and independently held in-flight clones remain charged until their own completion.
This prevents new Priming from waiting for capacity pinned only by retired work.

Lowered Viewer GPU frames and asynchronous heterogeneous CPU work carry the
existing media allocation leases as well as any Current protection already owned
by their inputs. Ticketless successors keep their ordinary allocation charged
through completion without acquiring Current protection. Retiring an evaluation
or evicting a Frame Store entry therefore cannot make in-flight source bytes
disappear from the physical ledger; completion drops the same shared leases.

Preview protocol tests run in the owning App library module context. They use
the actual `preview_media_residency` lease carrier and visual worker, including
native GUI and processor feedback dependencies. The carrier remains independent
of decoded-frame/color adaptation; tests retain real Frame Store resource and
protection leases without substitute payload types. App internal source is not
recompiled under a separate example module tree.

An ordinary queue-published Headless picture releases its exact evaluation reuse
owner when its real GPU completion is observed. That retirement uses the
submitted frame's captured Playback Intent, even if the Clock Master already
demands the next frame. Physical artifact identity and successful publication
remain required; current transport eligibility does not extend the completed
input lifetime. Frame Store entries and independent in-flight clones retain
their own leases, and retirement cannot consume the successor's Frame Demand.

Window `Current` GPU presentation reads the exact active-generation artifact
from the production Preview owner after validating the physical Window slot.
It does not select pixels from the Widget's previous visible frame. Promoting a
prepared physical output revokes the old Widget artifact before unregistering
its texture, including when the replacement later loses ticket authority.
CPU projection and GPU publication share the existing presentation-carrier
discriminator and Playback commit seam. Already-visible timing is reusable
only when the exact physical artifact was actually retained visibly; a new
buffer observes the ordinary presentation deadline.

A ready GPU picture with a running current Frame Demand does not synchronously
plan optional future media before publication. Window and Headless first commit
the actual output through the unchanged Playback ticket seam, then recapture an
owner-derived snapshot and refill through the same production Preview planner,
Broker, cold-activation horizon, and resource grants. A pending ticket cannot
invoke that refill seam. Priming, demand-free observations, unresolved current
work, and CPU fallback retain their existing planning paths; this ordering does
not renew a deadline or backdate the picture's visibility.

Linux NVIDIA native input uses the existing coherent Renderer admission snapshot
and Media worker-family CUDA selector. The Window and Headless device creation
entry enables enumerated interoperability extensions before publishing that
snapshot. CUDA transfers do not advance Timeline or Playback time. Their frame
owners retire only after GPU sampling, and failed native cleanup blocks the
existing consuming Renderer closure rather than producing a successful receipt.

Headless successor diagnostics separate candidate acquisition, the complete GPU
submit call, and prepared-output retention. Post-submit diagnostics separately
measure owner snapshot construction, callback registration, and progress-command
publication. These wall-time observations carry no deadline, readiness, or
qualification authority: a later successful run cannot clear a prior non-unit
frame advance, and a slow stage alone does not identify its blocking cause.

The common Headless presentation boundary retires speculative staged frames
whose transport epoch or quality revision no longer matches the current intent,
including during paused seeks that do not run realtime lookahead maintenance.
Past frames and, while stopped, future frames are also released even if the
epoch is unchanged. The exact current frame remains eligible for
promotion at natural end. This releases Adapter-owned native decoder leases
before a new decoder family waits for retirement acknowledgement. Submitted
GPU work retains its independent completion owners. Neither decoder admission
nor its retirement barrier is weakened to accommodate stale speculation.

Headless presentation diagnostics also time candidate acquisition, submission
retirement, stale-output retirement, physical promotion, demand completion and
preroll observation at their existing call boundaries. Slow-call logs distinguish
maintenance from the authoritative presentation commit without retaining another
snapshot, renewing a deadline, changing publication order, or asserting a cause
from elapsed time alone.


### Preview CPU admission after backend selection

A resolved frame evaluation carries the canonical complete CPU-materialization
estimate without making CPU execution mandatory. Timeline preparation admits
only CPU child materialization because it returns the root as a plan. Root GPU
execution uses the existing Viewer resource authority. Choosing inline CPU or
background CPU fallback requires admission of the complete estimate against
the current Preview CPU grant; background requests carry that same grant to the
worker. Thus large GPU pictures are not rejected for CPU buffers they never
allocate, while CPU selection cannot bypass nested-output or scratch limits.


Explicit project close/cancel and full idle-media release publish a full decoder
retirement through the existing residency coordinator and wake the existing
worker queue. Clearing Frame Store entries alone cannot close a still-active
interactive demux Session. Each worker retires both families on its own thread;
native output leases retain deferred destruction, so acknowledgement alone is
not proof of reaping. A rapid transport-family change preserves any unobserved
full retirement. Ordinary paused-frame reuse does not request this full trim.


Authored frame anchors and the final forward frame boundary lower to the first
integral nanosecond inside that frame (ceiling), using the same checked boundary
function as demand scheduling. A floor-then-frame round trip selects the previous
frame at fractional-nanosecond rates such as 30, 29.97 and 59.94 fps. Seek/shuttle
anchors, stopped synthetic handoff and natural-end clamping preserve authored
frame identity this way. Reverse frame exit and conservative presentation phase
error retain their distinct floor policy; measured audio device phase is not
replaced by an authored-frame estimate.

### Preview CPU owner propagation

CPU fallback requests carry the Runtime's existing generation cancellation
token. Nested and synchronous CPU composition borrow that same authority.
Shutdown cancels it before joining workers. Canceled fallback work delivers no
result, and the Runtime gates both Viewer and render-cache publication on the
current generation/epoch. Preview stopped evidence is distinct from no content,
correctness blockers and execution failures.


CPU fallback freezes the Preview resource decision's Effect execution Session
configuration as well as compositor working bytes. It no longer inherits an
unrelated default native grant. Each request reconfigures its exclusive scratch
and binds frame generation before composition; independently evaluable native
resources can survive frame changes, while cancellation still retires them.


### Transparent presentation timing qualification

An empty Timeline frame is a Ready-quality transparent candidate, not an
exception to Playback presentation deadlines. Runtime acceptance tests retain
the exact demand identity and complete the real App presentation seam at an
explicit observation time: the anchor and one nanosecond before the deadline
are Ready; the deadline and grace end are Degraded; one nanosecond after the
grace end is Late. Each case consumes the demand once and records only its
actual Ready/Degraded/Late delivery class. Functional tests do not use test-runner
wall-clock duration as evidence of realtime performance; deadline admission and
physical publication remain governed by their production observation seams.

Device-loss acceptance likewise establishes a nonzero Engine high-water mark,
then advances from that authoritative timestamp using checked arithmetic.
Frozen final output is explicitly older than the Engine clock, and the App loss
adapter must still complete the Synthetic handoff. No fixed absolute startup
timestamp or test-runner wall time is used to construct the stale-evidence case.


### Progress-worker retirement test ordering

The handoff regression exercises idle polling before submission admission and
keeps the exact submission pending until its completion signal is observed.
Its wait fixture represents a completed whole queue as a persistent state,
not a consumable sequence that idle polls can exhaust. It retains the bounded
nonblocking handoff, independent native readiness, real join and exactly-once
resource release assertions; product retirement deadlines are unchanged.

### Frozen transport during native audio reconfiguration

`HoldingForAudioConfiguration` retains play intent and the exact accepted
subframe phase while a native processor blocks the next root window. Engine
issues an opaque ticket naming its Epoch, Media generation and local hold
serial. Ticks, expired startup deadlines, ordinary device observations and
configuration completion do not advance or release this hold. Viewer receives
a persistent demand for the frozen coordinate; decoder ownership remains in
the active playback family. An explicit pause, stop, seek or new Epoch retires
the ticket. A superseding pending Media generation receives a fresh ticket
without clock advancement. Playback Evidence schema 7 records this state's
residency separately from running playback and recovery.

The first snapshot closes moving-clock authority provisionally. After Media
acknowledges the exact output-deactivation token, App projects one coherent
final callback snapshot using its paired old activation anchor. Engine accepts
it only for the current ticket/Epoch and qualified old stream, sample rate,
monotonic consumption and bounded uncertainty. If no usable device proof is
available, the previously accepted authority remains frozen. Finalization
updates the sample anchor once and keeps the hold. Callback-consumption
evidence retains its existing estimate grade; it is not hardware DAC drain
evidence. Pending retirement uses a bounded 2 ms Engine wake; after final
acknowledgement it introduces no clock-poll timer.

This layer provides no candidate-install or resume API. Native control service,
complete old/new host-owner peak admission, sole prepared-plan/PDC installation
and a fresh generation's device-ready preroll are still required before a
future resume transition can restore Audio Device clock authority.

Current Media pending generation admits both provisional Required and final
Quiesced notices. A seek/source retirement invalidates old queued notices before
Engine mutation. Unrepresentable final sample arithmetic does not invalidate the
exact software callback acknowledgement: the accepted phase is finalized without
refinement and retirement polling ends while playback remains held. Adjacent
device evidence uses the canonical elapsed/rate and uncertainty bounds.


## Finalized native configuration result stays paused

A product service completion may use `finish_native_audio_control_hold_paused`
only after it matches the exact Media renderer/pending-generation and a genuinely
quiesced, graph/PDC/resource-validated configuration candidate. Engine additionally
requires its current hold ticket, epoch and completed final callback observation.
It preserves `hold.phase_ns` when leaving the wait as `Paused`; reconstructing the
anchor from FramePosition would discard a subframe audio sample phase. This ends
the hot hold polling obligation without creating a running clock or admitting PCM.
Paused phase queries read this same accepted anchor at every later timestamp.
A typed Seek replaces it through ordinary transport intent; explicit Play creates
a fresh epoch in Priming with the normal frozen Synthetic preroll anchor.
Neither path selects Audio Master without its independent qualification.

The operation supplies clock authority only. It is not native configuration,
candidate ownership transfer, DSP-history restoration or full service integration.
Old generated cursor/PCM facts remain a separate Media/runtime obligation. A later
explicit Play/seek uses the normal fresh continuity generation, PDC/state-entry and
physical callback/preroll qualification before selecting Audio Master.


### Native audio control hold accessors

The canonical cleanup/configuration hold uses `native_audio_control_hold_ticket`,
`finalize_native_audio_control_hold`, and `finish_native_audio_control_hold_paused`.
They read, finalize, and settle the same `NativeAudioControlHoldTicket` issued by
the Playback Engine. Residency evidence uses `native_audio_control_hold_us` for
`HoldingForNativeAudioControl`. These accessors do not issue native editor or
authoring permission.

## Native author discontinuity and transport intent

Shared opaque editing may admit a real whole-root DSP discontinuity after output
quiescence. The finalized native control ticket retains the exact accepted
subframe phase. Only that still-current ticket can complete into a fresh epoch,
ordinary Priming and Synthetic preroll. Later user Pause, Seek or Stop retires
the ticket; historical native completion cannot restart transport. A paused
editor operation does not fabricate prior Play intent or preserved DSP state.

### Owned CPU working pixels through Viewer submission

The existing Frame Store issues a move-only Viewer work reservation before a
CPU working request is queued. Completion binds the actual Float32 Vec capacity;
growth beyond the admitted result reservation is refused. The shared resource
lease follows the immutable allocation through result transport, Store residency,
exact detachment and the existing GPU candidate/submission owner. Cache clearing
or eviction cannot release externally owned pixels. The final lease releases its
byte charge even after the Store has been dropped. Viewer aggregate diagnostics
include live work/results and detached owners as well as ordinary raster cache
entries. Budget reductions report retained overcommit and refuse more work until
owners retire; they do not manufacture reclaimed memory.

These bytes cover the known immutable working pixel allocation. Existing CPU
active/scratch and GPU recording grants remain required. Bounded transport/lease
metadata, Arc allocation bookkeeping, allocator rounding, device/driver resources
and OS memory remain separate coverage; this is not whole-process physical peak
or realtime acceptance. A persisted-frame cache and Viewer may conservatively
charge shared storage under their own grants while both retain it.

### Decoder-proved picture reuse

The App Frame Store adapter may serve another exact source target from a resident
CPU or native picture only when the complete physical decode and presentation contract
is unchanged. Media retains the concrete stream origin, time base and field
selection scale. Covering and strict-predecessor targets use the same exact
projection as decoder selection. Interior reuse requires an observed successor
boundary; packet duration alone cannot establish a reusable VFR interval.
Unknown clocks, approximations, incompatible metadata and exclusive-end targets
continue through decode admission.

The Playback Frame Store remains the sole residency owner. A compatible lookup
returns the original payload and allocation lease, touches its existing LRU entry
and protects that allocation for the new current demand. It creates no alias
entry, pixel transfer or additional decoder resource charge. The App rebinds the
complete request identity and temporal receipt using the existing media identity
function. The decoded pixels or native surface remain shared, including any lazy
working-color materialization of the CPU source.
