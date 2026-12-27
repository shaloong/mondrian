# Audio Authoring and Execution

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-audio / mondrian-media audio output. Related architecture: [audio-pipeline](../architecture/audio-pipeline.md).

## Vocabulary

### Realtime Audio Output Negotiation

The Media-owned, generation-local selection of one concrete physical monitoring contract from the selected device's enumerated CPAL output candidates and, where required, a platform stream contract. It requires the exact requested sample rate and channel extent, chooses one executable scalar format deterministically, retains host/device/configuration evidence and typed rejection codes, and never treats channel count as named speaker positions. Portable CPAL Mono/Stereo use explicit versioned conventions and Discrete remains ordinal. On Windows, representable named multichannel layouts use a dedicated event-driven WASAPI stream whose successful `WAVEFORMATEXTENSIBLE` initialization binds the exact derived speaker mask; CPAL's `DIRECTOUT` stream is never used as named-layout evidence.
_Avoid_: Default sample format plus arbitrary requested config, channel-count speaker inference, backend error string as the only evidence, device negotiation mutating a Sequence Program

### Audio Playback

The realtime path that owns output-device lifecycle, PCM preroll and consumption, render generations, underrun recovery, and consumed-media-position evidence for a Playback Session.
_Avoid_: Audio clock, UI-owned output stream

### Audio Sample Position

One signed integer position on an explicitly identified sample-rate timeline, resolved once from rational timeline time using a declared rounding policy.
_Avoid_: Floating-point seconds passed between audio render stages, sample index without rate

### Decoded Audio Source Window

One exact interleaved PCM block for a fingerprinted physical stream selection on a prepared Audio Render Contract. Runtime hot windows and media LRU windows may differ in size but preserve the same integer sample coordinates.
_Avoid_: Whole-file PCM as the source Interface, per-sample decoder virtual call, path-only cache identity

### Asset Audio Component Catalog

The Asset-owned persisted mapping from stable `AudioSourceComponentId` values to conservative physical-stream signatures and the complete source-revision evidence captured by the same probe observation. Initial default disposition may choose `primary`; relink never retargets an existing identity by index alone.
_Avoid_: Timeline-owned stream index, `0:a:0`, language/title as identity, silently rebinding after source replacement, calling file metadata a content hash

### Audio Source Selection

A short-lived media Adapter value containing one absolute container stream index, its probed native layout, and the source fingerprint that authorized the binding. It is part of decoded-window and persistent-Session identity and is revalidated at open.
_Avoid_: Author state, path-only decode key, channel count presented as layout

### Audio Signal Layout

The validated semantic layout and canonical interleaving order of one audio signal. It is either layout-independent Mono, a canonical non-empty set of named speaker positions, or a bounded 1–64 channel Discrete bus with deliberately absent speaker meaning. Standard Stereo, 5.1(side), 5.1(back), and 7.1 are canonical named-speaker values rather than channel-count aliases; channel capacity is always derived from the layout.
_Avoid_: Bare channel count as signal meaning, unordered speaker vector, treating Discrete channels as speakers, device channel index, `5.1` without side/back meaning, guessed six-channel ordering, representation mistaken for Adapter execution support

### Audio Component Edit

One persistent, placement-local selection and edit of a media audio component or nested Sequence Output, owned by exactly one Timeline Clip. Its stable author address is `(TrackId, ClipId, AudioComponentEditId)`; logical source selection and all field mutations use that same address and one atomic candidate-validation Interface. It owns enable/Role, edit-local gain/pan/fades/automation, and a restricted binding into an Audio Processing Scope; Track and Sequence range are always derived from the owning Clip. Timeline validates source kind and aggregate coherence, while an application Adapter separately proves recoverable Asset-catalog or child-Output membership before commit.
_Avoid_: Inspector-specific source payload, duplicated Track/range placement, entire audiovisual Clip treated as one audio stream, routing Bus

### Audio Processing Scope

One Sequence-owned shareable audio processing definition containing input trim/automation and an ordered Processor Rack. Multiple Audio Component Edits may bind to it with only a Scope ID and exact `scope_in`; it never owns placement, speed, source selection, or output routing.
_Avoid_: Second Clip, arbitrary time transform, implicit copy-on-write

### Compiled Audio Contribution

One non-persistent PCM-bearing execution branch derived from an owning Track/Clip plus one Audio Component Edit and its Audio Processing Scope.
_Avoid_: Persisted placement authority, user-routable graph node

### Audio Program Execution Demand

Immutable conservative evidence derived from one compiled, selected Program Output Signal Closure. `ProvenSilent` authorizes a consumer to omit the Runtime and produce exact silence; `RequiresExecution` preserves canonical Runtime construction whenever a routed Contribution or active Processor could produce source signal, a tail, or generated signal.
_Avoid_: App Track/Clip scan, “has audio track” heuristic, media-probe audibility guess

### Audio Audition Overlay

Open-Session, non-persistent intent that restricts only a root Sequence's compiled Track program sources while preserving the downstream Signal Closure. It is bound to one Authoring Session and Sequence, never enters Undo/dirty/export state, and is never inherited by a nested Sequence Runtime.
_Avoid_: Persisted Track solo, muting author state to audition, parent Track IDs applied inside a child Sequence

### Audio Meter Bank

One Session-local, block-atomic observation of every executed Track, Bus, and Program Output post-mute target for the same public Sequence sample range. Measurement is staged before scratch reuse and published only after complete block success; missing targets mean unexecuted, not zero. Its sample peak/RMS facts are neither true peak nor standards loudness.
_Avoid_: Per-target publication epochs, hidden-preroll readings, partial failed-block publication, callback locks/allocation, zero fabricated for an absent target

### Prepared Audio Schedule

One immutable Render-Contract-bound lowering of compiled audio semantics into dense topological node slots, destination-contiguous Route and Contribution ranges, Transition bindings, exact sample spans, validated automation event spans, liveness-assigned scratch slots, admitted processor-private Session storage, and a selected processor kernel backend. It is execution data, never author data, and a Render Session may scan neither author collections nor routing maps after preparation.
_Avoid_: Compiled Audio Program, runtime graph wrapper

### Audio Program

The Sequence-owned persistent authoring model for mixer channels, mix buses, typed routes, processors, automation, and exposed outputs.
_Avoid_: Project-global PCM graph, Track as mixer and bus

### Audio Routing Node

A persistent user-addressable Track Mixer Channel, Mix Bus, or Program Output with type-specific identity, ports, and lifecycle in one Audio Program routing model.
_Avoid_: Generic property node, universal untyped ID, generated Clip DSP operator

### Audio Route

A persistent typed connection between stable signal endpoints in one Audio Program. A processor-output source names one exact Track/Bus-rack processor instance and Main or a definition-owned auxiliary output key; it retains the producer's signal identity before later Rack processing and owner Mute, while following the existing owner Solo rules. Fanout shares that producer's execution and never implicitly sums unconnected outputs into Main.
_Avoid_: Node-name connection, array-index connection, hidden fallback route

### Audio Processor Sidechain Route

A persistent typed auxiliary connection from one exact Track/Bus strip port or processor-output endpoint to one stable Audio Processor Instance and definition-owned bus key. It participates in complete routing reachability and cycle validation but never sums into a Routing Node main input. Preparation must negotiate the key/layout against the realized processor contract and align the detector signal to the processor's main-input signal time.
_Avoid_: Soloing a Track to manufacture a stem, mixing detector PCM into the main Bus, plugin array-index bus address, unvalidated string lookup, callback allocation

### Audio Processor Instance

A persistent built-in or external audio effect instance identified by a stable definition. Each parameter captures the shared Parameter Schema plus one exact-time curve whose default is the unkeyed value, so unavailable external processors preserve editable author intent without a second static-value truth.
_Avoid_: Video EffectNode, plugin file path, registry index, opaque JSON effect

### Audio Processor Rack

An ordered collection of Audio Processor Instances at one explicit insertion point of an Audio Processing Scope, Track Mixer Channel, Mix Bus, or Program Output.
_Avoid_: Unordered effect set, format-specific VST chain, hidden master effect

### Generated Audio Processor Occurrence

One non-persistent prepared execution instance derived from an authored Audio Processor Instance plus its exact Contribution or Routing Node owner and insertion point. A shared Processing Scope may produce several occurrences; each owns independent mutable Session state.
_Avoid_: Sharing DSP state because author definitions match, flattening a Rack into aggregate gain, processor array index as identity

### Audio Processor Tail

The declared meaningful output extent after a Processor's input becomes silent: none, finite non-zero sample frames, or infinite. It excludes hidden algorithmic group delay/lookahead, which is a separate PDC fact.
_Avoid_: Latency alias, guessed reverb timeout, zero-valued finite sentinel

### Linked Sample-Peak Lookahead Limiter

The canonical built-in Processor whose fixed prepared lookahead observes the maximum absolute sample across every channel, delays the complete interleaved signal and its parameter time, applies one shared gain envelope, and reports that delay as algorithmic latency. It guarantees the authored sample ceiling, including a final rounding guard, but makes no inter-sample or true-peak claim.
_Avoid_: Per-channel image shifts, block-local lookahead, parameter automation moved by PDC, audible delay reported as tail, sample peak labelled true peak, callback allocation or window rescanning

### Audio Public Output Lookahead

The bounded internal sample-frame lead required to return one Program Output already aligned to its public Timeline coordinate. It is admission and capacity evidence, never public PCM delay or author-time offset.
_Avoid_: Leading silence exposed to consumers, nested latency propagated after normalization, device latency

### Audio Parameter Event Batch

A borrowed, Session-backed block of stable Parameter-ID lanes and exact sample-offset value events for one Generated Audio Processor Occurrence. Static values use one offset-zero event; varying curves are lowered sample-accurately without callback allocation.
_Avoid_: UI-rate parameter polling, per-block heap construction, plugin parameter index as semantic identity

### Audio Transition

An explicit Sequence-time-bounded relationship between two Audio Component Edits that applies a declared pair of sample-domain gain curves after their component/scope-local processing.
_Avoid_: Overlap inferred as crossfade, unary fade processor, Track-wide dissolve

### Audio Role

A Sequence-owned single-valued semantic classification for an Audio Component Edit, optionally parented to another local Audio Role; “role” and “subrole” describe hierarchy position rather than different entity types.
_Avoid_: Project-global role object, routing node, display name as identity

### Standard Semantic Key

An optional namespaced classification value used for templates, matching, search, and presentation without replacing a Sequence-local Audio Role identity.
_Avoid_: Global Role ID, dynamic routing selector, mutable Project authority

### Sequence Semantic Catalog

The Sequence-root collection that owns Audio Roles and other authoring semantics shared by its Timeline, Audio Program, and public output interface.
_Avoid_: Project role registry, Mix Graph node collection

### Generated Audio Stage

A non-persistent IR operation deterministically lowered from Clip, Lane, Transition, Route, or processor authoring semantics.
_Avoid_: User-routable Clip node, anonymous diagnostic stage

### Audio Render Admission

A per-execution decision that requested logical audio outputs, exact artifacts, processors, decoders, state, and buffers are prepared.
_Avoid_: Audio-device availability, deadline guarantee

### Monitor Sink Admission

A per-listening-path decision that a user- or workspace-scoped monitor graph is bound and prepared to feed one physical device.
_Avoid_: Program Output compatibility, transport permission

### Signal Closure

The resolved typed audio dependency subgraph required to produce selected logical outputs under one processing contract.
_Avoid_: Consumer purpose, scheduler window, hash alone

### Audio State Domain

The mutable DSP state scope determined by a Signal Closure, continuity epoch, processor origins, nested instance path, time mapping, direction, and processing mode.
_Avoid_: Global processor state, cache entry, fingerprint-equivalent graph

### Sequence Output Port

A stable typed audio output explicitly exposed by one Sequence for nesting, playback, analysis, or delivery.
_Avoid_: Child track reference, output array index, implicit stereo mixdown

### Delivery Mapping

A Project or export-job contract that packages selected Sequence outputs into files, containers, channels, and delivery metadata.
_Avoid_: Internal stem selection, physical device routing

### Monitor Path

A user-, workspace-, or session-scoped graph that maps logical program outputs to physical listening devices without changing the Audio Program.
_Avoid_: Program master processor, project-owned device ID

### Isolated Audio Processor Worker

The exclusive supervised child process that owns one mutable external processor instance. Parent and Worker revalidate one exact execution/render/auxiliary-bus/parameter contract, exchange PCM and sample-accurate events through Session-preallocated fixed shared storage, and use a versioned bounded loopback control protocol. The parent owns per-operation deadlines, poisoning, termination, and reaping; a crash, access violation, hang, disconnect, or protocol failure cannot resume that instance. This is failure containment, not a hostile-code security sandbox or evidence that a particular VST3/CLAP ABI Adapter is available.
_Avoid_: loading external plugin code in the Mondrian process, process-per-block execution, unbounded pipe PCM, plugin-created alternate mixing, treating panic isolation as crash isolation, or advertising native plugin availability from the generic Worker boundary alone

## Relationships

- **Audio Playback** may offer an Audio Device Clock Master only after stream health, PCM preroll, and media phase satisfy Playback Policy.

- **Physical Audio Output Evidence** proves that a concrete CPAL or exact-mask Windows WASAPI output stream repeatedly consumed production PCM at a bounded callback cadence. It is not acoustic loopback evidence and cannot prove the waveform reached a physical connector, amplifier, or speaker.

- Every **Audio Sample Position** carries its sample rate. Positions at different rates cannot be compared or subtracted without an explicit resampling Adapter.

- Every Sequence, Audio Render Contract, PCM render request, decoded source cache, and PCM buffer carries one **Audio Signal Layout**. Capacity is derived from that layout. The DSP core can preserve named/custom and Discrete buses, but each media, plugin, device, and export Adapter must negotiate an exact lowering; current FFmpeg execution admits only explicit mono/stereo/5.1(side) matrices and may not infer semantics from a channel count.

- A **Prepared Audio Schedule** is the only graph representation interpreted by an **Audio Render Session**. Preparation assigns dense node/contribution/scope slots, contiguous incoming Route ranges, exact active sample spans, Transition bindings, scratch liveness, and the CPU kernel backend; author maps and general Route searches cannot enter block execution.

- Semantic compilation closes a muted Track's `PostMute` edges before dependency binding while retaining its `PreFader` and `PostFaderPreMute` sends. Audio Track visibility is presentation state and never gates PCM. Only the resulting selected Signal Closure may publish **Audio Program Execution Demand**; App and UI Modules may neither walk Tracks/Clips to infer audibility nor treat Track mute as closing a pre-mute send.

- CPU scalar reference and runtime-selected SIMD implementations consume the same **Prepared Audio Schedule** and must produce identical PCM for the supported processor set. SIMD is an execution choice, never a second semantic compiler.

- Concurrent misses for the same complete **Decoded Audio Source Window** have one decode leader. Persistent media decode Sessions are bounded by source revision plus output contract; sequential reuse, cold open, and random restart are distinct evidence classes and cannot share one latency claim.

- Each Sequence exclusively owns one **Audio Program**; ordinary PCM routes cannot cross Sequence ownership.

- An **Audio Program** presents one typed routing graph of **Audio Routing Nodes** without forcing Track, Bus, and Output to share an untyped identity or lifecycle; a Track Mixer Channel uses its owning audio Track identity.

- An **Audio Route** connects stable typed endpoints and can never target a **Generated Audio Stage**.

- Every independently processable **Audio Processing Scope** and every **Audio Routing Node** may own explicitly placed **Audio Processor Racks** using the same **Audio Processor Instance** author model for built-ins, VST3, CLAP, and future host adapters.

- An **Audio Processor Instance** addresses automation by stable instance and parameter identity; display names, property-path suffixes, plugin file paths, and parameter indexes are never authoritative.

- Audio Processor Instance IDs are unique across every Scope/Track/Bus/Output Rack in one Sequence. Current preparation preserves Rack order and creates one **Generated Audio Processor Occurrence** per execution owner; a shared Audio Processing Scope never by itself shares mutable DSP state. Any coalescing requires proof of the complete Audio State Domain and must preserve identical execution semantics.

- Every generated processor receives an allocation-free **Audio Parameter Event Batch** whose lanes retain stable `ParameterId` order and whose sample offsets are block-local. ABI normalization and capability reduction belong only to the concrete processor Adapter and must fail closed when exact delivery is unavailable.

- An intentional audible delay is Processor signal semantics, not PDC-compensable algorithmic latency. A Processor may declare nonzero algorithmic latency only when the Host must align hidden lookahead/group delay; meaningful output after silence is instead an explicit **Audio Processor Tail**. Equal sample-history lengths do not make these meanings interchangeable.

- The built-in **Linked Sample-Peak Lookahead Limiter** is the first production nonzero-latency Processor: Lookahead is a non-automatable millisecond author parameter rounded upward once onto the prepared sample grid, while Ceiling and Release retain their signal-time automation through the Processor's own delay. One fixed-capacity monotonic peak window gives amortized constant work per frame, every channel shares the same gain, and a fresh Audio State Domain clears delay, window, and envelope history. This contract proves only sample-peak limiting; true-peak requires a separately qualified oversampled detector.

- Audio plan preparation checked-sums every realized occurrence's processor-private Session bytes, aggregate PDC delay-line bytes, and **Audio Public Output Lookahead** against explicit **Audio Render Contract** budgets. Session construction must reproduce the admitted totals; overflow, excess, or Factory contract drift fails before callback execution.

- Component automation uses Audio Component Edit-local rational time, Scope automation uses Audio Processing Scope-local rational time, Track/Bus/Output automation uses Sequence-local rational time, and an **Audio Transition** interval is Sequence-local; compilation maps each domain once to exact sample offsets. Execution subtracts each prepared stage's input-signal delay before evaluating its automation or Processor parameter batch, so PDC cannot shift author time.

- An **Audio Transition** names exactly two Audio Component Edits and does not affect other overlapping material; overlap without a Transition remains ordinary summing.

- Every parallel input to a sum or Transition is delay-compensated from declared processor and nested latency; internal floating-point mixing neither normalizes, soft-clips, nor limits without an explicit authored processor.

- Each **Audio Role** belongs to exactly one **Sequence Semantic Catalog**; its optional parent is a **Strong Entity Reference** in the same catalog, and the resulting hierarchy must be acyclic.

- Each separable Audio Component Edit has zero or one authoritative **Audio Role**; ancestors are implied by hierarchy, while independent tags and routing duplication cannot masquerade as additional Role assignments.

- A Track may materialize a default **Audio Role** when authoring an otherwise unclassified Audio Component Edit, but moving that edit does not silently reclassify it; a mixed Bus has no authoritative single Role.

- A **Standard Semantic Key** may suggest matches between Audio Roles in different Sequences but never establishes a reference or changes existing authoring semantics.

- Audio Component Edits, semantic projections, and output-family selectors use local **Audio Role** identities; a Project may derive indexes and coordinate atomic edits across Sequence snapshots but owns no live role graph referenced by them.

- Every **Generated Audio Stage** retains a deterministic origin reference for diagnostics, caching, and per-instance DSP state allocation.

- Preview, playback, audition, analysis, and export compile the same author semantics into generated operations; they may schedule differently but cannot reinterpret processor order, automation, transitions, latency, or nesting.

- An **Audio Audition Overlay** is transient root-consumer intent: only the selected root Sequence compiler receives it. Recursive child public outputs compile their canonical Program, and a failed Runtime replacement restores the prior open-Session intent.

- An **Audio Meter Bank** publishes all executed Channel Strip targets under one successful-block serial. Hidden priming and incomplete execution are never observable, and target absence cannot be presented as measured silence.

- A **Prepared Audio Schedule** propagates algorithmic latency, **Audio Processor Tail**, stage input-signal delay, and state-entry obligations through every Contribution, port-specific Route, and processor rack. The selected Program Output normalizes its total latency into bounded **Audio Public Output Lookahead**; a normalized nested public output enters its parent with zero algorithmic latency while retaining its independent state-entry obligation.

- Each stateful nested Sequence instance owns a private continuity epoch stream. For a nondecreasing parent time map, the nested Runtime enters lazily at the first demanded child sample and evaluates every skipped child sample in order, so speed mapping cannot skip processor history. Generic stateful reverse evaluation is invalid until a processor-specific reverse contract, checkpoint replay, or materialized child output proves block-partition-invariant semantics; stateless nested output remains freely indexable in either direction.

- **Audio Playback** attaches one explicit Enter operation to the first PCM window of each render generation and Continue to every later window. The Timeline PCM Adapter maps that generation to the Runtime continuity epoch and rejects duplicate entry, missing entry, generation mismatch, or a non-contiguous sample coordinate; it never infers entry from a changed start sample.

- A PCM renderer declares either independent windows or generation-owned state. Only independent-window failure may become exact-duration silence; failure or PCM-contract violation after generation-owned state has advanced invalidates the whole generation, clears its output, hands Clock Master to Synthetic, and re-enters a fresh generation at Playback's authoritative position. Fresh-generation retries are bounded; exhaustion enters explicit RenderBlocked state until a deliberate reprime boundary.

- **Audio Execution Owner Closure** is a captured two-phase protocol. Playback freezes the PCM continuity model before trait erasure, signals only prebuilt atomic/cancellation seams at begin, and consumes its render, renderer-retirement, output/device, and Audio Source owners against one absolute deadline. Opaque renderer errors and FFmpeg child/pipe owners are retired only by their tracked background owners; safe completion values may cross back to Playback. Native decoder construction uses an independent bounded startup lane. Its move-only completion retains a teardown-producer lease through install or retirement, so read cancellation never waits for OS spawn and queue closure cannot strand a late child. Physical decoder capacity counts active, queued, partial, unclaimed, terminating, and EOF-finalizing Sessions until child and pump retirement. Default, stale, timed-out, detached, abandoned, or residual-owner receipts always fail closed.

- Equal **Signal Closures** may share immutable plans, but mutable processors share an **Audio State Domain** only when all continuity and evaluation identities also match; fingerprints alone never authorize state sharing.

- An **Audio Program** exposes one or more stable **Sequence Output Ports** and never binds physical listening devices.

- A parent binds nested PCM through the child's stable public output identities and records any semantic assignment separately against parent-local **Audio Roles**; it never references child-internal Audio Role identities.

- A **Delivery Mapping** packages Sequence outputs but cannot address private child tracks, buses, or routes.

- A **Monitor Path** consumes logical Sequence outputs and cannot alter program or exported samples.

- **Audio Render Admission** and **Monitor Sink Admission** are independent; a missing Monitor Sink never invalidates an Audio Program or stops Synthetic Clock transport.

- During `Priming`, **Audio Playback** may render and queue PCM but must keep device consumption inactive. Only `Playing` or `Recovering` grants consumption permission; a late/missing video frame cannot revoke it or rotate the audio render generation.

- **Audio Playback** records isolated underruns without changing Clock Master; sustained missing-sample evidence enters recovery through a continuous Synthetic handoff and fresh preroll.

- An **Audio Render Session** crosses its source Adapter Seam once per active Generated Audio Contribution block using ordered absolute source-frame coordinates; reverse, repeated, and non-contiguous mappings cannot force a per-sample Interface or move time-mapping authority into media decode.

- A stateful **Audio Render Session** begins unentered, accepts a fresh continuity epoch plus exact first sample, and thereafter admits only exact contiguous blocks. Reusing an epoch, skipping coordinates, or continuing after an execution error is invalid; a fresh entry resets Session history. A stateful Contribution occurrence remains pending until its exact causal execution interval begins, then receives contiguous local callbacks through its declared tail; it is never advanced across pre-Clip silence. Discontinuity causes remain coordinator evidence and are not processor-owned rule keys.

- CPU scalar, CPU SIMD, isolated plugin, and optional GPU execution are prepared processor backends for the same compiled semantics, not alternate Audio Programs. A GPU backend must declare and account for batch/transfer latency, PDC, state ordering, cancellation, bounded in-flight storage, and device loss; the audio callback never waits for GPU work.

- A nested Sequence is one instanced composite audio source in its parent; it consumes selected **Sequence Output Ports** and owns independent mutable DSP execution state.
