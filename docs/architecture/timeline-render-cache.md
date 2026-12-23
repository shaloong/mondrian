# Timeline Render Cache

`mondrian-render-cache` is the persistent, content-addressed cache for complete
post-Effect/post-composite Timeline frames. It sits below Preview scheduling
and above ordinary frame materialization. It is distinct from both source
proxies and the playback-owned in-memory Preview Frame Store.

## Semantic boundary

A cache artifact contains a complete working-linear RGBA32F frame with its actual canonical Core alpha representation
before Program Output and monitor adaptation. A hit therefore re-enters the
same renderer Viewer output stages as an ordinary composite. It cannot encode
an sRGB UI raster, display profile, stale presentation decision, Playback
epoch, GPU texture owner, decoder lease, or Export quality substitution.

The identity is complete by construction rather than a caller-filled digest
bag. `mondrian-core` carries opaque resolved-visual value types; Renderer binds
one exhaustive node materialization to exact Prepared Visual time, authored and
execution rasters, working space, color-engine identity, and a render-semantics
epoch. The Preview source Adapter canonicalizes every resolved element,
including transforms, opacity/blend, compiled Effect fingerprint and required
frame seed, generated-source identity, recursive nested-frame identity, and
every exact media source revision/sample/interpretation.

The media projection deliberately normalizes `NativeCpu`, compact CPU YUV, and
native decoder surfaces to the same Full semantic representation. Reduced and
proxy rasters remain distinct. Decoder/provider/backend choice, selected GPU
handle, queue generation, and diagnostic execution path cannot rotate a
persistent content identity when the promised pixels are the same. Conversely,
source revision, source sample, picture geometry, alpha interpretation, input
color/RAW development, working space, Effect graph, transform, or raster
quality names a different identity.

Interlaced execution does not cache a woven delivery picture. Each field is an
ordinary complete working-linear progressive sample whose exact doubled-grid
`FramePosition`, source field-processing contract, dominance, and picture scan
participate in the resolved identity. Prepared visual author fingerprint v4
includes Sequence field order. The later field prefilter/weave and encoded scan
tags are delivery work and remain outside this pre-Program-Output Store.

`mondrian-render-cache` accepts only that opaque resolved identity plus the
physical artifact envelope of exact output extent, image sampling, lossless RGBA32F format, and
the Core alpha-format admission set. Actual artifact association must be admitted by that identity. There is no public partial builder or raw-digest
constructor. Program Output, authored Preview codec/format, monitor/ICC,
Scopes, signal warnings, scheduling, and author revision are excluded because
they do not shape the cached pre-Program-Output working pixels. Viewer output
identity remains a separate presentation key.

Only a cross-call-reusable resolved plan with
`SequencePreviewSettings::cache_enabled` may receive an identity. Stateful,
external, or otherwise uncacheable Effects bypass lookup and publication.
Immutable content addressing provides local invalidation: authoring, relink,
color, geometry, quality or format changes name a different artifact instead
of clearing unrelated cache entries.

## Artifact and Store

Artifact schema 3 (`MNDRC003`) stores little-endian RGBA32F compressed with
Zstandard. The header binds the key, format and lengths. The checksum covers
actual alpha association, working color space, extent, image sampling and decoded
Float bits. Both directions validate the physical envelope and byte limits.
A corrupt artifact is rejected even when local removal fails.

Three versions serve different purposes. The `timeline-render-v3` directory groups
the physical artifacts. The `mondrian.timeline-render-cache.identity.v8` domain
invalidates earlier placement math. The resolved visual epoch versions upstream
pixel semantics. Changing pixel math must rotate the relevant identity even
when the binary layout stays the same.

Publication uses `mondrian-storage`'s durable sibling replacement. The Store
indexes only `aa/bb/<digest>.mrc` where `aabb` is the start of the lowercase
digest. Startup reconstructs order from modification time with path as a tie
breaker. Hits update recency in memory only. Eviction charges compressed bytes,
skips a locked file for the rest of that pass and keeps its charge until
removal or a confirmed miss. The budget can be exceeded while removal is
blocked. Cache contents never enter `.mdp`.

## Disk policy and maintenance

The editor chooses one machine-local preview store at startup. Default roots
are `%LOCALAPPDATA%\Mondrian\cache` on Windows, `~/Library/Caches/Mondrian` on
macOS and `$XDG_CACHE_HOME/Mondrian/cache` on Linux (use `~/.cache` when XDG
is absent or relative). A missing absolute root disables this optional cache.
The working directory is never used as a fallback. Project proxy locations
and the in-memory frame store have separate owners and budgets.

Preferences displays the current store, occupancy and hit/miss counters. Saved
policy edits take effect at next startup. Online clear runs on the existing
cache worker, under the store's writer ownership, and reports its own terminal
result. Active Preview may repopulate cleared entries.

Run the following CLI commands with the editor closed. The configure example
uses the platform default path, a 20 GiB logical budget and 2 GiB of reserved
free space. Replace `default` with a quoted absolute directory to move future
writes. A path change leaves the previous directory untouched.

```text
mondrian --preview-cache status
mondrian --preview-cache configure default 20 2
mondrian --preview-cache clear
mondrian --preview-cache reset
```

The editor reads `preview-cache.json` under the app data directory. Configure
and reset publish the policy atomically for the next startup. Capacity and
reserve use whole GiB, with positive capacity and a nonnegative reserve.
Malformed settings leave the cache unavailable until corrected or reset.
Status reports the effective policy and compressed artifact bytes. Clear
removes only recognized artifacts in the current versioned namespace.
It leaves directories, the writer lock, unknown files and other versions
alone. A running writer excludes other writers and offline cleanup, not
read-only status. If cleanup fails it can be partial. Check status again.

Writes check available space for a complete temporary sibling before
replacement. A low-space decision skips publication without clearing the
store. Eviction makes room for the final compressed charge before writing,
crediting a replaced artifact once. Locked entries count toward the budget.
Space checks are snapshots, not guarantees against other writers on the
volume or filesystem overhead. A failed cache operation leaves ordinary
rendering available.

## Concurrency and Preview Adapter

One dedicated worker owns scanning, filesystem I/O, compression,
decompression, validation and disk eviction. Its command and result queues are
independently bounded. Lookup/publication admission is non-blocking and
deduplicated by exact identity; Busy, Miss or cache failure always falls back
to ordinary production rendering.

The service exposes both ordinary and deadline-bounded consuming shutdown
boundaries. `shutdown_and_wait` closes both channels and synchronously joins the
sole worker only for an explicit caller that accepts an unbounded wait. Qualification first calls the
repeat-safe, non-blocking `begin_shutdown`, then consumes the owner through
`shutdown_until` with the campaign's shared absolute `Instant`. That bounded
path polls `JoinHandle::is_finished` and joins only after completion is proven;
it never enters an unbounded join. A worker still active at the deadline is
detached and the typed receipt records both timeout and detachment, so
`all_workers_terminated` fails closed. The same receipt distinguishes clean
termination, panic, invalid same-thread shutdown, timeout, and detachment.
Preview endurance closure consumes that receipt instead of inferring worker
return from an empty queue or object Drop. Ordinary `Drop` closes both channels,
joins only an already-finished handle, and otherwise detaches immediately; it
cannot freeze the UI thread or provide qualification evidence.

Preview retains the cache service's exact startup and terminal evidence inside
its own shutdown receipt. A production cache configuration is required: start
failure, missing terminal evidence, panic, timeout, same-thread skip, or detach
all make the aggregate Preview closure dirty. Unit-test Preview compositions
may explicitly mark the cache as not required, but production cannot infer
`NeverStarted` from a failed startup.

The App Adapter retains at most one verified working hit for immediate
promotion and a bounded negative-identity set to prevent UI poll storms. A hit
is uploaded as one identity working layer, then follows the ordinary Viewer
Program Output and monitor-adaptation path. Paused CPU correctness rendering
and the bounded GPU-failure CPU worker can publish complete working results;
they never perform compression or disk I/O themselves.

GPU playback does not read every completed frame back merely to populate the
cache: that would add a full-frame device-to-host copy to the realtime path.
Future explicit background Timeline rendering may populate the same Interface
under its own resource slot. Export does not consult this cache unless a future
immutable delivery policy explicitly opts in and validates compatible quality;
the default Export path always renders from its frozen production snapshot.

Preview prepares its cache Adapter before creating native workers. Production
still requires attempting the cache; a deliberately disabled test cache is a
different state from required-but-unattempted or failed construction. The actual
returned service is installed before subsequent diagnostics/construction can
unwind. Its owner-free native shutdown facts are serializable without replacing
the consuming receipt with a projected success flag. Partial Preview closure
binds these facts to exact startup inventory; normal Preview qualification still
requires the existing required-cache closure predicate.


### Preview closure inventory replay

The cache worker shutdown receipt supports typed deserialization for independent
owner replay. Preview requires a configured cache to carry an actually started,
synchronously terminated worker and matching `Terminated` aggregate evidence.
A disabled test cache is valid only with no worker, no startup failure and a
`NotStarted` aggregate; a required cache cannot borrow that empty inventory.

## Actual association and finite artifacts

The identity signs an explicit admitted Core format set; it never guesses the
result of native negotiation. The header carries the actual association. Writes
and reads check that tag, extent, finite RGBA samples, exact Opaque alpha one and
the coverage range when the representation declares coverage. Associated Float
zero-alpha emission, signed/above-one alpha and raw signed-zero/subnormal bits
survive compression and a fresh service read. Alpha conversion is execution
work outside this store. External/uncacheable effects still bypass production
cache eligibility; an artifact type does not grant graph reuse.


## Effect amount semantic identity

Exhaustive App materializations encode the entire Core Effect-pass policy,
including Mix versus explicit Normal Over. The frame semantic epoch is 3 for
both prepared and standalone materializations, separating old cached pixels
from the corrected Adjustment amount law. A policy is not inferred from a
missing optional field after plan lowering. Sequential Viewer work still
reserves the exact shared pixel grant; a pending next-generation evaluation
may return Loading before it reaches the actual live residency refusal. An
actual GPU submission completion returns its retained owner, whose subsequent
retirement releases the physical CPU charge. No cache clear or test-side flag
substitutes for that owner lifetime.
