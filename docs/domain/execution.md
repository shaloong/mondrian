# Execution and Platform Contracts

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-core / mondrian-platform / domain-owned execution services. Related architecture: [execution-resource-coordination](../architecture/execution-resource-coordination.md), [gpu-native-renderer](../architecture/gpu-native-renderer.md).

## Vocabulary

### Monotonic Runtime Clock

A process-local nondecreasing elapsed-time source used for lifecycle ages, expiration, and execution evidence. It is never authored/media time and never advances a Playback Session.
_Avoid_: Clock Master, Timeline Time, wall-clock timestamp, UI event-loop timer

### Execution Cancellation Token

Monotonic, cloneable generation authority shared by schedulers, runtimes, and concrete media Adapters. Cancellation never resets a token; a new generation receives a new token. Canceled execution may not populate success caches or terminal failure memory.
_Avoid_: Resettable flags, Adapter-owned generation truth, caching canceled results

### Execution Work Intent

The minimal cross-domain value language for priority, an optional Adapter-lowered deadline, generation cancellation, and terminal disposition. It is not a scheduler: Preview frames, waveform analysis, thumbnails, proxies, and Export retain domain-owned admission, capacity, worker, and resource policy.
_Avoid_: Universal media worker pool, cross-domain job enum, one global capacity or eviction policy

### Platform Execution Contract

The shared production semantics and typed capability/evidence Interface implemented by Windows, macOS, Linux, and Headless Adapters. Project, Timeline, Playback, Audio, Effects, Color, Viewer, and Export Modules consume this contract without acquiring an OS graphics API, native handle, or platform-specific synchronization rule. D3D12, Vulkan, Metal, VideoToolbox, VA-API, window-system, audio-device, and display-management details remain inside their concrete Adapters. A platform may lack current real-device qualification evidence, but it cannot substitute a Windows-only Implementation, an untyped success, or semantically incorrect pixels/time as support.
_Avoid_: Cross-platform placeholder, Windows semantics behind a generic name, D3D12 handle in a shared render Interface, missing hardware evidence treated as missing architecture, backend-dependent author model

### Execution Resource Decision

A versioned immutable product-policy snapshot that projects machine memory class, real domain-owned worker phase, fixed-cadence Product Process Tree memory, and whole-system pressure into a distinct typed decision for each execution Module. A projection contains only fields that domain consumes; each Module applies it idempotently behind its existing queue and lifecycle Interface.
_Avoid_: One padded background-decision shape, presentation-rate memory probing, pending-minus-deferred presented as Running, universal worker pool, cross-domain job authority, canceling running work by policy, changing source/color/export semantics, inferring success or failure

### Execution Terminal Evidence

One immutable terminal classification for a Module-local execution attempt: generation, cross-domain priority, completed/failed/canceled/superseded/rejected disposition, and deadline status. Domain diagnostics retain the detailed reason and resource evidence.
_Avoid_: Boolean success, tracing log as completion truth, UI-inferred cancellation, shared type owning domain failure taxonomy

## Relationships

- **Execution Work Intent** is shared language, not shared scheduling ownership. Every consumer Module must define its own bounded admission, cancellation checkpoints, resource budget, publication rule, and domain evidence; Export may never contend in a realtime pool merely to reuse the Interface.

- The **Platform Execution Contract** is implemented throughout M1/M2 for Windows, macOS, and Linux; only physical qualification is staged. Shared Modules must compile and preserve the same project/time/color/alpha/audio semantics on all three platforms. Backend-specific graphics and media resources cross a Seam only as opaque typed capability, ownership, synchronization, and terminal evidence; absence of a correct native path produces an explicit correct fallback or blocker. Windows-only real-device evidence cannot certify Linux/macOS, while missing Linux/macOS hardware access cannot justify a platform-specific shared Implementation.

- Platform Adapters own OS services and OS facts; they do not independently certify a device-bound graphics capability. Native decoded-frame import support belongs to the concrete Renderer runtime created from the active wgpu Adapter/Device/Queue, and App admission combines that immutable support snapshot only with exact media-surface facts. A second D3D/Metal/Vulkan probe would violate device locality even when it reports the same API family.

- Every admitted background analysis attempt reaches exactly one **Execution Terminal Evidence** disposition. Rejected admission, dependency failure, cooperative cancellation, and stale publication are distinct and cannot collapse into a missing cache entry.