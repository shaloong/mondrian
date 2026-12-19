# Playback and Frame Work

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-playback. Related architecture: [playback-engine](../architecture/playback-engine.md).

## Vocabulary

### Playback Session

One contiguous transport run with a stable epoch, timeline mapping, rate, direction, and clock policy.
_Avoid_: Player instance, preview session

### Transport State

The user-visible stopped, paused, priming, playing, recovering, or ended condition of a Playback Session.
_Avoid_: Playback boolean

### Clock Master

The single authoritative elapsed-media-time source for a running Playback Session.
_Avoid_: Current video frame, UI timer

### Frame Work Deadline

An opaque Adapter deadline paired with its remaining duration at admission, then lowered once into the Frame Work Broker's Monotonic Runtime Clock for queue, cancellation, and completion decisions.
_Avoid_: UI comparison closure, decode-completion `Instant`, renewed timeout after queueing

### Frame Demand

A versioned request for the best frame needed at a timeline position before a presentation deadline. Priming uses its independent bounded limit; a running demand expires at the target's next exact media-frame boundary in the active Clock Master phase, while Paused and Ended demands are untimed.
_Avoid_: Render request, preview refresh, `now + one frame` deadline renewal

### Frame Delivery

The timestamp-bound terminal outcome of one Frame Demand, including readiness, execution path, degradation, and blocker evidence. The Playback Engine is the only authority that can apply it and produce the corresponding accepted/rejected state-and-clock-phase evidence.
_Avoid_: Preview result, terminal outcome without completion time, Adapter-composed acceptance/evidence

### Frame Presentation Ticket

Opaque authority binding one Frame Demand identity, its final presentation deadline, and the only allowed on-time quality outcome for a CPU or GPU Presentation Adapter.
_Avoid_: Preclassified ready result, UI-ready flag

### Frame Request Binding

The latest Frame Demand identity, Adapter deadline, and typed physical-resource scope atomically attached to one opaque frame-work key; a reusable completion may satisfy this binding only when the resource scope still matches, while an obsolete cancellation cannot consume it.
_Avoid_: Worker-captured demand identity as final authority, semantic key alone as physical-ownership identity, separate pending and completion ownership

### Frame Work Broker

The Playback Module that atomically owns frame-work admission, payload-preserving rebinding, queued transport, worker-lane-bound in-flight execution leases, generation invalidation, active Playback Demand supersession, preemption, lowered deadlines, cancellation, worker-completion stamps, and completion binding while treating media payloads and absolute Adapter clock values as opaque data. A payload-free bind may update already-owned work only for the exact semantic key and typed physical-resource scope; otherwise the Adapter must acquire a new move-only payload before admission. One active Playback Demand may bind multiple media keys, but synchronizing its successor removes every older unstarted `Current/Playback` payload; an older in-flight execution may finish only for locality and cannot regain publication authority.
_Avoid_: Independent scheduler and worker queue, Adapter-owned worker-activity counters, key-only worker completion, UI-owned priority rollback, Adapter-composed freshness/preemption queries

### Frame Cancellation Evidence

Playback-owned, all-run evidence from an authoritative cancellation request through the first cooperative execution checkpoint to worker return, partitioned by Playback, Interactive, and Still frame-work class.
_Avoid_: UI counter families, full worker lifetime as cancellation latency, one cleanup budget for unlike work classes

### Playback Quality Policy

The allowed temporary preview resolution and user-selected proxy/original policy for a Playback Session.
_Avoid_: Quality flag

### Playback Evidence

Structured events and aggregates proving clock, scheduling, delivery, degradation, synchronization, and recovery behavior.
_Avoid_: Debug log

## Relationships

- A **Playback Session** has exactly one active **Clock Master**.

- A **Playback Session** has exactly one **Transport State** at a time.

- One user Play or Seek intent applies its Sequence identity, semantic revision, evaluation grid, content boundary, position, and resulting Transport State atomically and rotates exactly one playback epoch; an App Adapter cannot expose intermediate reset/seek/play states.

- A **Playback Session** produces zero or more **Frame Demands**.

- Each **Frame Demand** produces at most one terminal **Frame Delivery**.

- App presentation completion returns the accepted, ticket-classified **Frame Delivery** separately from whether the public Transport snapshot changed. Adapters must not use snapshot mutation or Evidence-counter deltas as a proxy for terminal acceptance; `Ready` and allowed `Degraded` are presentable, while `Late` is not current output.

- The current **Frame Demand** is the sole source of truth for terminal identity and target. Playback position changes refresh that demand atomically; the Engine cannot retain a parallel target field that can diverge under Audio Device Clock updates.

- Reissuing a running **Frame Demand** for the same target and a new quality revision or Clock Master handoff cannot extend its existing presentation deadline. A mid-frame or tardy observation receives only the active clock phase remaining to the target's next media-frame boundary; every terminal ticket remains immutable and cannot be revived by a timer or later Clock observation.

- A **Frame Request Binding** is resolved atomically at completion. If the same semantic frame key is rebound while work is in flight, a reusable result adopts the latest binding; a canceled or incompatible old execution leaves the newer binding pending.

- One Playback Session has one active **Frame Demand** identity for queued current work. All media keys in that demand's complete visual closure remain eligible, while a newer identity atomically supersedes every older unstarted `Current/Playback` binding even when the execution generation is unchanged. Superseded in-flight work may retain decoder locality but cannot publish a current result or failure.

- Every queued or executing frame request belongs to exactly one **Frame Work Broker** lifecycle. Admission and queue capacity cannot disagree, and only an execution lease or explicit synchronous Adapter completion may resolve its Frame Request Binding.

- `app::preview_access_mode` is the application scheduling Adapter over the **Frame Work Broker**. It owns media keys, access-mode admission, bounded job transport, and worker-lane mapping without depending on Widget or Window modules; `app_ui` consumes it and cannot host a second scheduler.

- The **Frame Work Broker** records the selected worker lane on the execution lease at dequeue and derives priority, class, lane residency, and cross-lane evidence from that same lifecycle state. Adapters may rename fields for their report schema but cannot maintain parallel activity counters.

- The **Frame Work Broker** derives each execution's cancellation disposition, request age, and execution-lease age from one Monotonic Runtime Clock sample under one lifecycle lock. Adapters may translate that evidence into domain-specific diagnostics, but cannot reconstruct it from separate freshness, competing-work, codec-entry, or timestamp queries.

- The first **Frame Work Broker** close records one immutable closure instant in its **Monotonic Runtime Clock**; every executing lease observes `BrokerClosed` with age from that instant. Repeated close cannot renew the cancellation budget, and an Adapter stop flag has no timing authority.

- The **Frame Work Broker** samples one **Monotonic Runtime Clock** Adapter exactly once for each atomic lifecycle operation that establishes or compares time. A regressing Adapter sample is clamped to the last observation and recorded as fail-closed evidence; it can never move an age backward or masquerade as valid timing proof.

- A **Frame Work Deadline** is lowered exactly once at Broker admission. Rebinding the same in-flight key replaces its deadline with the latest binding, while cancellation reports the earliest applicable deadline, invalidation, or preemption request.

- A worker records completion in the **Frame Work Broker** before crossing its result channel. Later UI polling resolves freshness against the latest binding but cannot change the recorded on-time/missed deadline result.

- A media **Adapter** contributes the Broker-owned execution-lease age at first checkpoint and return exactly once to **Frame Cancellation Evidence**. `app::preview_access_mode` exclusively maps the Broker's atomic disposition, access mode, and bounded speculative budget into Adapter cancellation reasons and Playback work classes; workers and UI reports cannot reconstruct timing from the later codec-function entry instant. The Playback Module alone aggregates causes and evaluates request-to-checkpoint plus class-specific checkpoint-to-return budgets.

- Successful decode/cache completion is nonterminal readiness. A CPU or GPU **Presentation Adapter** must complete the exact **Frame Presentation Ticket** only after it has produced a usable Viewer output; the Playback Module compares the real completion timestamp with the ticket deadline and emits `Ready`, `Degraded`, or `Late`. Cancellation/failure paths may terminate earlier without presentation.

- A Viewer stale lifecycle state does not terminate a **Frame Demand**; only a deadline/policy decision may emit `StaleAvailable`, while an in-flight worker retains the chance to deliver `Ready`.

- A **Playback Quality Policy** constrains every **Frame Demand** in its Playback Session.

- A correct CPU frame produced after hardware decode was explicitly requested but did not execute is a presentable `Degraded` **Frame Delivery**. It contributes recovery pressure; observed hardware decode with CPU transfer and native GPU-resident decode remain `Ready` paths.

- Executed decode quality is stored on the decoded frame itself and survives prefetch and Preview Frame Store reuse; it is aggregated across the final composition before creating a **Frame Presentation Ticket**. Job identity is not a substitute for execution quality.

- **Playback Evidence** records state and clock transitions without owning them.

- **Playback Evidence** uses bounded versioned events and aggregates from real Frame Demand, Frame Delivery, Clock Master, seek, and Audio Playback observations; capability probes alone cannot satisfy execution gates.

- **Playback Evidence** distinguishes a one-frame Clock Master advance from a multi-frame observation and counts skipped intermediate frame targets without enqueueing obsolete current work.

- **Playback Evidence** detailed-event eviction is normal bounded retention, not observation loss. Metric population count and maximum cover the entire run exactly; percentile estimates use a declared fixed-capacity deterministic reservoir.

- Every Clock Master observation or handoff that changes the authoritative timeline frame must publish a matching current **Frame Demand** in the same Engine transition; position, demand target, and delivery identity cannot temporarily diverge.

- An ordinary complete-GPU Viewer output becomes usable after Adapter registration and ordered submission to the same GPU queue used by its consumer; neither Window nor Headless claims fence completion at that publication seam. A heterogeneous CPU-prefix/GPU-tail output remains unpublished until its exact completion callback is observed and the completed batch is validated. Both complete the same **Frame Presentation Ticket**, and device capability alone is not execution evidence.

- The **Playback Engine** owns the only accepted-observation monotonic high-water mark. App wall-clock projection and Playback Evidence mirror it; neither can advance time independently, and a stale identity is rejected before its timestamp is accepted.

- A healthy active audio stream with temporarily stale callback evidence is **Uncertain**, not lost: its last consumed-sample fact remains frozen while the predicted device phase continues at nominal rate and its conservative uncertainty grows with callback age. A newly active stream is also Uncertain while active callback consumption is smaller than the host-reported remaining playback delay, because no nonnegative effective device position is yet proven. That position is never clamped or invented. The current Audio Device Clock Master may coast only for one bounded grace interval. Explicit device/stream failure is **Unavailable** and selects Synthetic Clock Master immediately; grace expiry also hands off continuously to Synthetic.
