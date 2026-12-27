---
status: accepted
---

# Restore native audio state before preparation

## Problem

The VST3 convenience loader prepares buffers at its internal 44.1 kHz/512-frame
defaults before applying the Host configuration. Component state is restored
later and can change the bus topology. Post-load metadata validation therefore
cannot bound those earlier allocations. Applying the final Mono/Stereo channel
limit to the default topology would also reject a component whose saved state
legitimately restores a different layout.

Checking only sample arrays misses inactive-bus pointer arrays, activation and
arrangement inventories, meters, caller-owned buffers and old/new ProcessData
overlap. A later storage visitor cannot provide admission before allocation.

## Decision

Add an explicit deferred load-preparation policy, separate from optional,
immutable processing-resource bounds. The generic Eager policy remains the
default. Deferred loading initializes and connects the same component/controller
without preparing DSP buffers or activating default audio/event buses. It does
not resubmit the component's current arrangements as a new host request.

The product probe, cold worker and rebuilt worker use Deferred. Restoring
before the first setup applies component/controller state only. The restored
bus declarations guide any request for the render layout on Main input and
outputs, preserving the declared Auxiliary input masks and bus indices.
Negotiation runs on the stopped component. Its accepted layout must match the
request and the resulting buffer geometry must satisfy the processing bounds.
A wider pre-setup declaration may be read as metadata. It cannot size sample
planes outside the grant.

The first successful setup precedes audio/event activation acknowledgements and
ProcessData construction. The metadata probe activates without starting DSP to
measure latency and tail. Cold and rebuilt workers verify the same admitted facts.
Pending-input guards and the retained live configuration transaction continue
to govern their respective boundaries.

An isolated preparation with authored static overrides can apply them in one
bounded silent block on a disposable DSP instance. If latency or tail changes
without a new restart request, the control owner captures a bounded execution
seed and closes that instance. A fresh restore must preserve the negotiated
ports, event and parameter metadata, unrelated parameter values, and measured
latency and tail through native start. Only those verified facts and the seed
enter the prepared factory. The author document retains its original opaque
state and exact parameter curves. New callbacks remain owned by normal runtime
restart service.

This follows the [VST3 processor lifecycle](https://steinbergmedia.github.io/vst3_dev_portal/pages/Technical%2BDocumentation/Workflow%2BDiagrams/Audio%2BProcessor%2BCall%2BSequence.html):
state restoration is permitted before setup, while bus activation belongs after
successful setup. The generic Eager ordering is not qualified by this decision.

The SDK checks each actual allocation-driving count, channel total and frame
extent. Its checked request uses actual owning-type layouts and a conservative
buffer-family peak: `2P + 2A + Q + W + 2L + M`. P covers ProcessData and sample/
pointer storage at F64 width; A covers audio activation vectors; Q covers owned
and raw arrangement arrays; W is the consumer's single retained F32 bus-buffer
set; L covers queried layouts; M is preallocated meter channel storage. Inactive
caller samples and SDK pointer arrays remain included. Deferred meters have no
valid channels until preparation succeeds and never grow during DSP callbacks.

The original native lane profile carries this separate peak through strict IPC19
and the existing parent Session scratch admission for retained creation. The
child recomputes the same-binary preparation profile before binary access. This
does not move discovery probes or manual Unprobed validation launches behind
the canonical Root grant; those existing entry boundaries remain separate.
Bounds are not a second grant.
Fresh uses the same Host policy, drops the previous Plugin before new loading,
and retains its one W; it does not invent two overlapping Plugin instances.

Cold and Fresh first validate class, buses, parameters and events, then use the
original native start and compare exact latency/tail before publishing Ready or
installing the Fresh Plugin. No process/PCM call occurs before that comparison.
The old Eager load implicitly activated before validation; Deferred exposed that
activation-dependent latency was being compared too early. The deliberate error
order is now static metadata, native start, then execution facts. The official
[call sequence](https://steinbergmedia.github.io/vst3_dev_portal/pages/Technical%2BDocumentation/Workflow%2BDiagrams/Audio%2BProcessor%2BCall%2BSequence.html)
permits these UI queries in Processing. No extra activation API or state owner is
introduced, and failed matching remains terminal with the original hold/fees.

The Host's `initial_process_mode` seeds the existing PluginImpl mode in that same
load body, before preparation. Worker and probe builders use their original
request mode; Fresh reuses the same Host. The SDK default remains Realtime. Explicit non-Realtime Eager loads also
receive the builder's actual rate/block size at first setup. Prefetch reuses the
existing capability check before preparation or Deferred return; the standalone
SDK helper rejects non-Realtime initial modes rather than dropping this input.

## Migration and validation

Finite Windows qualification is complete for this buffer family: SDK404,
Audio770 and App181 ordinary controls, plus 27 native exact controls (ten SDK,
sixteen Audio/Product and one App). Eager/no-bounds 33-bus, zero-channel and
fallback controls remain passing. The real DLL default-six-channel to saved
Stereo case, first Offline/48k/4-frame setup, Event16, original Note/initial-input/
zero paths and real MDA rescan pass. The actual Runtime latency failure turns green
under its unchanged assertions after the activation-phase correction; seed and
App regressions pass. Resource tests cover checked geometry, actual overlap and
exact/one-byte-short parent admission. These are finite functional conditions,
not release-performance or complete-heap acceptance.

This request excludes other metadata, COM payloads, complete Arc allocations,
plugin/module/OS heaps and physical memory commitment. It does not qualify full
heap usage, realtime safety, other platforms or every SDK load path. Audio DAG,
author state, Timeline semantics, project format and retirement authority remain
unchanged. The current capability matrices remain the qualification authority.

The SDK real-DLL control verifies first-setup mode with an explicit Offline
positive and a default-Realtime refusal under the same restored state/rate/block
conditions, preserving the original state audit and PCM assertions. Root wiring
and its existing Product/App regressions pass; those Product controls do not
independently capture the mode of the first native setup.
