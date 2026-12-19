# Media Execution

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-media / mondrian-app media adapters. Related architecture: [media-pipeline](../architecture/media-pipeline.md).

## Vocabulary

### Preview Decode Cancellation Fact

The media Adapter's immutable first-observation fact for one canceled decode: one typed execution checkpoint plus an ordinary cooperative observation, FFmpeg blocking-I/O interruption, or parent-enforced isolated-demux termination. It complements Broker-owned cause and timing evidence; it does not own cancellation authority or infer timing.
_Avoid_: unit `Canceled`, parsing FFmpeg error text, reporting process termination as an FFmpeg callback return, last checkpoint instead of first observation, media-owned cancellation reason

### Decoded Presentation Extent

The proven half-open stream-PTS interval `[start, end)` during which one decoded video frame is authoritative. A positive decoded duration supplies a provisional end, an observed successor PTS may shorten it, and unknown extent proves only the exact start. Evidence interpretation is independent of access mode: Playback and deterministic Still require containment, while Scrub alone may publish a non-covering candidate as Degraded.
_Avoid_: Half-frame tolerance, nearest PTS presented as exact, selected-start equality as the only VFR correctness rule

### Thumbnail Execution Service

The UI-independent App Module that resolves exact source/color identity, admits and cancels deterministic still work, owns bounded raster/failure residency, and publishes terminal execution evidence. It retains its actual native worker and closes shared admission, bounded transports and publication identities before consuming that worker under one original deadline. Concurrent consuming closure is explicitly unavailable, never an invented empty inventory; later closure retains the first immutable receipt. Its product output is a validated encoded RGBA raster; Widget payloads exist only in the Window Adapter.
_Avoid_: Widget-owned FFmpeg worker, unbounded completion channel, cache keyed only by AssetId, stale publication after relink or color-generation change, UI raster as execution payload

### Proxy Generation Service

The AppState-owned, lazily started deep Module that unifies import, user, and Playback-recovery proxy demand under one exact artifact key, bounded project generation, fair domain queues, cache-root execution capacity, recoverable failure memory, and terminal evidence. Media owns freshness, encoding, and cancellable FFmpeg artifact production; Window and Preview callers own no second dedupe registry.
_Avoid_: Process-global app dispatcher, unbounded FIFO, worker blocked on a limiter after falsely entering Running, permanent Preview request set, project-close orphan transcode, automatic retry storm

### Preview Decode Session Context

The explicit worker-owned media execution context for packet-source/codec state, DPB, and hardware-surface pools. Playback has one continuous slot; Scrub and GPU-resident exact Still share one Interactive slot; CPU Still has one physically separate slot. Every native output carries a weakly observed lease through App and renderer clones. A slot cannot seek, flush, or change contract while its prior native output remains owned. After the final lease retires, a healthy slot may be reused only when its conservative source revision, isolated/direct packet-source execution family, and codec/output contract still match; incomplete source metadata never authorizes reuse. `IsolatedDemuxTermination` poisons the packet source and retires the complete paired Session without first flushing an unreusable codec context. Residency-family retirement is acknowledged only after every published native-output lease has retired. Idle and worker shutdown clear the complete context.
_Avoid_: hidden production TLS cache, unbounded or alternating native session pools, entering/seek-flushing the codec while its previous native output is still owned, flushing after isolated-demux termination, treating the last access mode as a terminal-state substitute, acknowledging residency retirement while a completion or renderer still owns its output

### Preview Demux Isolation Boundary

The media-internal recoverability seam that moves only `AVFormatContext` open, stream discovery, seek, and packet reads into one terminable packaged-helper process per source Session while retaining `AVCodecContext`, DPB, hardware device, and native GPU surfaces in the parent Preview worker. Its versioned bounded protocol validates native paths, launch identity, real FFmpeg library ABI, stream/codec identity, packet ownership, ordered non-zero command IDs, seek completion before codec flush, and pull-based packet responses. Playback, Scrub, and Exact use the same reusable `open/seek/read/close` Interface in production; direct in-process format ownership remains only an explicit unconfigured test/diagnostic Adapter.
_Avoid_: child-process RGBA as the native path, serializing FFmpeg pointers, `AV_PKT_FLAG_TRUSTED` across IPC, unbounded packet buffering, helper path discovery from `PATH`, callback cancellation presented as recoverability, claiming Playback isolation from an exact-Still-only vertical slice

### Isolated Media Probe

The media-owned one-shot Helper process that canonicalizes one native source path, captures complete conservative source-revision evidence, runs the bounded FFmpeg metadata/limited-frame probe, verifies the same source revision again, and publishes exactly one versioned bounded response. The parent owns cancellation and a monotonic deadline, kills and reaps the complete Helper on either, and the Asset Library transaction revalidates the returned fingerprint before mutation. Media Import, Relink, and Audio Component refresh/rebind share this physical Adapter while retaining independent queues, generations, commit rules, and terminal evidence.
_Avoid_: FFmpeg probe on a detachable App worker thread, Project or Asset Library handles in the Helper, unbounded stdout/stderr, helper discovery from `PATH`, string success without a typed snapshot, source fingerprint sampled only before probe, cancellation reported before child reap

### Preview Decode Execution Progress

A lock-free, single-writer evidence snapshot for one Preview media worker: the exact current FFmpeg/media stage, request/progress sequences, FFmpeg interrupt-callback poll/cancel sequences, the request that last observed callback cancellation, and cumulative process-isolated demux command/lifecycle facts. A helper launch owns one non-cloneable evidence lease; ready and cross-request reuse require completed protocol facts, while clean/canceled/failed/forced termination is published only after that child is reaped. It is observable by the UI-independent Preview Production Runtime and Headless acceptance but owns no timeout, cancellation, recovery, or scheduling decision.
_Avoid_: Debug log as liveness proof, helper executable configured as helper execution proof, read-count heuristics as cross-request reuse, process disappearance as a guessed terminal reason, coarse `codec` bucket, callback installed presented as callback polled, callback cancellation presented as call return, watchdog hidden in the media Adapter, progress sequence treated as completed work, UI-owned worker health

### Waveform Analysis Service

The UI-independent App Module that resolves asset/source revision, admits bounded background work, owns generation cancellation, decodes through a private bounded audio-source cache, retains revision-keyed envelopes and failures, and publishes bounded terminal evidence. The media Module owns only streaming PCM-to-envelope math; the Timeline receives a shallow nonblocking lookup Adapter.
_Avoid_: Widget-owned FFmpeg state, whole-file PCM, path-only or asset-only cache key, unbounded channel, global thread-local cache

### Media Field Processing Session

The source-Session-owned, decode-keyed conversion from stable decoded scan
evidence into canonical full-height progressive field-time frames. It preserves
exact `tt`/`bb`/`tb`/`bt` transport evidence, uses motion-adaptive field-rate
processing for qualified TFF/BFF input, resets temporal state on seek/cancel,
and rejects mixed scan, changing dominance, residual interlace, or a required
GPU-native payload.
_Avoid_: Coded-first/display-first conflation, per-frame filter graph, metadata-
only deinterlace, proxy silently erasing scan identity

## Relationships

- The concrete FFmpeg Adapter returns exactly one **Preview Decode Cancellation Fact** when cancellation becomes effective. `AVIOInterruptCB` records the first active in-process `input_open`, `stream_info`, `seek`, or `packet_read` checkpoint only when that call returns; ordinary cache, codec, frame-materialization, and external-process checks remain cooperative facts. Killing and reaping an isolated demux helper is a distinct `IsolatedDemuxTermination` fact and poisons that packet source; it must never be reported as callback interruption or reusable format state. Reused Sessions reset observation per request. App Runtime evidence may aggregate the fact but may not replace Broker cause/timing evidence with it.

- Each production Preview worker owns exactly one **Preview Decode Execution Progress** observer for its lifetime. A non-cloneable, thread-safe bootstrap is consumed to construct the non-`Send` FFmpeg context on that worker; only read-only observer clones cross back to App diagnostics. Media call sites publish before entering potentially blocking FFmpeg operations, while the FFmpeg callback publishes every poll and whether it observed the current request canceled. The same observer records isolated-demux launch, validated-ready, acknowledged Seek, Packet/EOF Read, cross-request reuse, active/peak process count, and exactly one post-reap terminal class without creating a second Registry. Poll progress, callback cancellation, FFmpeg call return, helper process reaping, and Broker lease completion are distinct facts. The observer may identify a stalled call or an unpolled/ignored interrupt but can never authorize teardown, substitute for a returned execution lease, or claim that an in-process codec call is cancellable.

- The **Preview Demux Isolation Boundary** is the only recovery authority for a non-returning FFmpeg format call. One helper owns one source revision and serves strictly ordered, single-in-flight seek/read commands; it is never a multi-source pool and is not spawned per frame. The parent samples cancellation at most every 250 µs, disconnects bounded IPC, terminates and reaps exactly that helper, poisons the paired packet source, and reports the active Seek or PacketRead checkpoint before returning. That fact makes the complete packet-source/codec Session ineligible for recovery or reuse; the worker retires it directly rather than flushing hardware codec state that has no valid source to resume. Protocol buffers, packet payloads, side data, codec extradata, keyframe anchors, error text, stderr evidence, and response queue depth are independently capped; the helper may never place OS-native paths on its command line or transfer process-local FFmpeg ownership. EOF leaves the Session seekable, clean close is bounded, command/protocol/FFmpeg failures fail closed, and only a new process with a new nonce may reopen a changed or poisoned source.

- The **Waveform Analysis Service** is the sole product owner of Timeline waveform execution. Its key includes asset identity and source revision; project rebinding rotates generation, relink/removal can evict one asset, canceled/stale results cannot populate the success or failure cache, and paint/layout code can only issue a nonblocking lookup.

- The **Thumbnail Execution Service** is the sole product owner of asset-thumbnail work. Its exact key includes source path/fingerprint plus resolved input/range/working/output color contract; generation and pending ownership gate publication, raster bytes and entries are independently bounded, and the Window Adapter performs the only zero-copy conversion to a Widget image.

- The **Proxy Generation Service** is the sole App owner of derived proxy demand. Same-key Import work can be promoted by Playback recovery or explicit user intent without duplication; cache-root `concurrent_jobs` is acquired before a request becomes Running, project rebinding cancels queued and FFmpeg-active attempts, automatic exact failures are retained while an explicit user request may retry, and only current-generation completion publishes success.

## Media probe and Preview source evidence

The physical Media probe does not infer color from file names. Bounded complete
H.264 SPS records in avcC or Annex B can supply an explicit quantization range,
or Annex E's inferred limited range when video_full_range_flag is absent.
The retained evidence names that provenance and cannot authorize primaries,
transfer or matrix. CPU and native decoded-frame materialization use the same
immutable source contract's missing-matrix policy; explicit and unsupported
frame matrices retain precedence. Playback-owned bounded terminal-failure memory
retains the original decoder explanation for Viewer projection.

Container metadata bytes are validated before Rust text interpretation; invalid
UTF-8 fields supply no interpretation evidence. Explicit attached-picture
disposition excludes album artwork from Timeline picture streams. Asset kind
follows actual picture-stream identity even when timing is unproved or the file
extension suggests audio. Packed RGB ordering/alpha and full-range planar YUV
layouts remain explicit sampling facts. H.263's fixed BT.601 quantization is
retained as codec-defined evidence; other untagged codecs do not inherit it.

Raw DV picture cadence comes from FFmpeg's validated DIF-header profile, not
the demuxer's timestamp tick rate. The original stream PTS/time base remain
unchanged. NTSC DV 4:1:1 is an explicit source layout; it uses the existing CPU
materializer rather than being relabeled as a compact 4:2:0/4:2:2 surface.

Asset thumbnails include their exact representative Source Sample Target in
request, failure and raster identities. Known videos use ten percent of their
stream duration capped at thirty seconds; proven stills and unknown durations
use zero. This temporal selection does not inspect brightness or infer color.
