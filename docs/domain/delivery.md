# Export, Reference Output and Broadcast

Detailed vocabulary and relationships. Read the entries relevant to the task;
[CONTEXT.md](../../CONTEXT.md) provides the cross-domain map.

Implementation owners: mondrian-export / mondrian-reference-output / mondrian-broadcast. Related architecture: [professional-delivery](../architecture/professional-delivery.md), [reference-output](../architecture/reference-output.md), [broadcast-qc-and-ancillary](../architecture/broadcast-qc-and-ancillary.md).

## Vocabulary

### Timeline Export Snapshot

One immutable execution capture containing a root Sequence, only the nested Sequence closure selected by the prepared visual schedule and encoded Audio Program Output, the exact selected `PreparedVisualProgram` set from one stable Effect Definition Registry Revision, exact range-selected root/nested `CompiledAudioProgram` occurrences keyed by Sequence, public Output, and projected dependency window, one internally consistent media-dependency record per selected file-backed Media Asset, the selected range, and the exact Project Color Environment. The same frozen Programs produce the visual media/Transition/nesting evidence and routed audio Component demands stored beside them. Queue admission recomputes author-derived evidence, rejects mismatched Program content even when IDs/revisions were reused, validates physical media/Component completeness and selected Transition picture handles, and byte-freezes every selected Basic Title face under a separate grant. A deserialized or manually assembled snapshot has no executable attachment and must prepare and validate one before admission. Workers consume the captured visual and audio Programs, frozen font bytes, and frozen Asset identities; they never recompile against the live Effect registry, rescan author Tracks/Clips for audibility, or query the live system font catalog. Generated Asset Library identities do not become file dependencies. Capture rejects missing/cyclic selected internal references and offline selected media before admission; off-range, visually hidden, post-mute-gated, disabled, or non-encoded-audio sources cannot poison the job. A selected pre-mute Route remains executable, and Audio Track visibility is presentation state that never excludes PCM. The snapshot then executes independently of later Project edits, Effect-definition replacement, font installation/removal, or closure.
_Avoid_: Whole-Project clone, four parallel asset maps, live Asset Library/Effect Registry/font-catalog lookup from the worker, path without source revision, Sequence-ID-only audio Program cache, revision number without bound Program objects, media-presence audibility heuristic, snapshot presented as persisted author state

### Smart Render Video Reuse

The conservative Export optimization that replaces pixel rendering and video encoding only when the frozen Prepared Visual Schedule proves one continuous, full-range, 1x file-backed Media Clip with identity Transform/Opacity/Blend, no overlap/Transition/generated/nested content, no enabled Effect or Mask, and no placement interpretation override; the frozen media probe then proves exact codec/profile/raster/cadence/picture/signal/color compatibility with the resolved Delivery Contract. The current route reuses only the complete selected source video stream, so it never invents arbitrary GOP-trim safety. Media independently hashes the ordered encoded packet payload before and after remux, ordinary output validation still proves codec/profile/GOP/signal/audio/duration, and source revision is rechecked before durable publication. Any missing or contradictory evidence silently selects the complete render/encode path; it never weakens correctness or publication.
_Avoid_: Asset-count passthrough guess, Track rescan in an Export worker, source-copy across a color View, arbitrary `-ss` packet trim, keyframe flag treated as closed-GOP proof, remux success treated as packet identity, Smart Render failure treated as job failure when the complete render path remains valid

### Reference Output Module

The machine-local deep execution Module that pairs one canonical full-raster
Program Output with exact 48 kHz Audio Program intervals and one canonical
Ancillary Frame, admits one closed
physical signal, and owns bounded scheduled playout through a DeckLink/AJA
Adapter Seam. It binds device authority to exact Sequence revision and Project
author generation. Viewer scaling, comparison, monitor/ICC, Scopes, warnings,
Monitor Path PCM, Export publication, device routing preferences, and vendor
ABI handles are outside the clean-feed semantic payload. A simulated Adapter
can prove Module behavior only and permanently carries non-hardware evidence.
For qualification, every open-scoped provider resource transfers into the
Session and the entire Module—including its Adapter/bridge root—is consumed on
one absolute-deadline coordinator; only a joined coordinator plus clean
schema-versioned Session facts proves release.
_Avoid_: Viewer window as SDI output, Project-owned device ID, implicit device conversion, per-frame rounded audio, independently scheduled ANC, fake device when SDK is absent, simulated output presented as hardware qualification

### Broadcast QC Profile

The immutable versioned contract consumed by the Broadcast QC Module: source-document hash, encoded-signal identity, exact pre/post-Legalizer observation tap, active picture, ordered thresholds/severities, bounded evidence capacity, and explicit external obligations. Export scans contiguous real delivery pictures before encoder consumption and blocks publication on `Fail` or `Incomplete`; a finished-file re-decode, approved PSE/BT.1702 result, and broadcaster qualification remain separate evidence.
_Avoid_: Generic hard-coded broadcaster thresholds, flash candidates presented as certification, FFmpeg probe presented as content re-scan, Smart Render bypassing requested QC

### Ancillary Frame

One frame-addressed, canonical, collision-safe, bounded inventory of ST 291 Type 2 packets. The Broadcast Module alone owns ADF/parity/checksum and registered ATC/AFD/CDP transport lowering; Reference Output atomically schedules the inventory with the exact picture and Audio Program interval. Caption text authoring, CEA semantics, ST 436 carriage, and physical line/field readback remain explicit unqualified Adapters.
_Avoid_: Display timecode as ATC authority, Basic Title inferred as captions, raw caller words treated as validated packets, ANC scheduled outside the video/audio bundle

### Export Execution Service

The instance-owned offline Module that admits immutable Timeline Export Snapshots into a bounded dedicated queue, reserves final output identities, owns attempt generations and cancellation, consumes each heavy payload once, and exposes only bounded lightweight lifecycle/evidence snapshots. It shares cross-domain execution value semantics but not worker capacity with Preview, Thumbnail, Waveform, Proxy, or realtime audio.
_Avoid_: Process-global queue, universal media worker pool, UI-mutated job status, unbounded terminal Project retention, enqueue success after worker failure

### Professional Delivery Contract

One exact constrained IMF RDD 45, AS-11 X9, or SMPTE DCP product row frozen in
the ordinary Export Snapshot. The Export-owned deep Module alone lowers it to
wrapped essence, metadata, CPL/PKL/AssetMap where applicable, profile-specific
independent reimport, and identity-bound durable publication. Tool discovery
is profile-local and fail-closed; author metadata remains typed, while raster,
cadence, signal, audio, and color endpoints must exactly match the row.
_Avoid_: Generic “IMF-compatible” toggle, invented AS-11 metadata framework, placeholder RegXML, self-generated XML as its own conformance oracle, package files written directly to the final route, external-tool success treated as durable publication

### Export Deliverable Publication

The typed filesystem boundary for one exact admitted absolute output route and frozen namespace policy. Admission requires an existing canonical parent directory. `CreateNew` is the default and atomically preserves any route created during a long export; explicit `OverwriteExisting` is final-publication-time last-writer-wins authority, not admitted-identity compare-and-swap. Export reserves one unique direct sibling object through the shared Storage Adapter, releases only that identity-bound path to FFmpeg, reclaims and proves the same object before validation, then publishes under that frozen policy. `Completed`/`Published` require durable publication evidence; pre-namespace failure retains the validated partial, a target proven to name the new object without confirmed crash durability is `DurabilityUnconfirmed`, and an unprovable namespace postcondition retains `NamespaceIndeterminate` artifact evidence projected to queue state `OutcomeUnknown`.
_Avoid_: FFmpeg writing the final path directly, path-only partial ownership, deleting a validated partial after pre-namespace failure, private ReplaceFile/rename logic, validation success treated as publication success, late cancellation overriding typed publication evidence

### Export Pipe Frame Contract

The Export-owned exact storage representation crossing an encoder frame Seam. Encoded RGBA8/16 UNORM and true Float16/Float32 master samples are closed, distinct variants carrying their actual FFmpeg pixel format, interleaved or planar layout, byte width, renderer boundary precision, clamp policy, and packing rules. Current 8/10/12-bit video codecs select only encoded UNORM staging; a renderer `Rgba16Float` intermediate never reclassifies `rgba64le` bytes as half float. UNORM serialization validates finite input, clamps once to `[0, 1]`, and quantizes; float serialization validates finite/range constraints, preserves extended-range RGB without clamp, requires normalized finite coverage Alpha, and uses FFmpeg's real `rgbaf16le` or planar G/B/R/A `gbrapf32le` layout. Native Float32 TIFF consumes the same planar contract through an exact lossless interleaving Adapter, never an integer inspection boundary.
_Avoid_: Naming UNORM16 transport Float16, deriving pipe scalar type from GPU texture format, interleaving a planar FFmpeg format, silently mapping NaN/Inf, clamping true float masters, expanding RGBA8 into a nominal high-bit pipe

### Image Sequence Master Module

The Export-owned deep Module that resolves one `ImageSequenceFormat` into the renderer frame contract, exact scalar/channel representation, extension, Alpha capability, encoder Adapter, output pixel format, independent decoder/header validation, durable per-frame content inventory, and whole-directory publication. PNG8/16, OpenEXR Half/Float32, DPX16, TIFF16, and TIFF Float32 are explicit product representations; generic `DeliveryBitDepth` remains the 8/10/12-bit video-codec setting and cannot stand in for half/float identity. FFmpeg image2 owns all formats except native Float32 TIFF. OpenEXR Half deliberately crosses the encoder Seam as planar Float32 and quantizes exactly once inside the EXR encoder, because the packaged FFmpeg's packed Float16 conversion clamps extended-range RGB; independent decode proves the published channels are truly Half and retain negative/greater-than-one values. Every frame is decoded and its true sample representation proved before manifest schema 2 is durably written and `OwnedPublicationDirectory` crosses the create-new namespace Seam.
_Avoid_: Extension inference as format authority, a nominal high-bit preset backed by RGBA8, treating decode success as Half/Float proof, DPX Alpha claims without a contract, float legalizer clamp, publishing a partially encoded directory, modeling an input folder as one StillImage

### Professional Mezzanine Codec Module

The Export-owned deep Module that resolves DNxHR, AVC-Intra, and uncompressed RGB/YUV authoring into one exact encoder, container, raster/cadence, depth, chroma, range, pixel format, coding structure, finished-output identity, and frontend default contract. DNxHR LB/SQ/HQ are 8-bit 4:2:2; HQX is 10-bit 4:2:2; 444 is 10-bit RGB. AVC-Intra Class 100/200 are software-only 1920x1080 square-pixel progressive 23.976–30 fps, with the built-in Class 100 preset fixed to video-only MXF 1080p25 because the current MXF Adapter does not preserve independently verifiable PCM channel-layout identity. MOV uncompressed 2vuy/v210/raw RGB/r210 are exact 8/10-bit representations. Runtime qualification checks encoder options/pixel formats, every row completes a real encode and independent re-probe, codec tags/levels are validated where the container exposes them, and the media Adapter reimports DNxHR and uncompressed identities exactly. XAVC and AVC-Intra Class 50 remain unrepresented: generic H.264-in-MXF is not an XAVC contract, and Class 50 needs a preset-owned anamorphic SAR model.
_Avoid_: Generic all-I H.264 labeled XAVC, encoder registry treated as conformance, hardware H.264 substituted for AVC-Intra, raw pipe transport confused with uncompressed output essence, arbitrary codec/profile/signal combinations, missing MXF audio layout guessed from channel count

### Persistent Reference Output Pump

The validation-only phase owner that freezes exact Sequence ID/revision, Project Author Generation, one exact-source Timeline Export snapshot, and one shared Timeline/physical cadence phase before device open. Its persistent visual Session reuses Export's production decoder, title, prepared Program, Effect, color, and composite owners to produce authored full-raster Float32 working composites under explicit Reference Output intent; its independent public Audio Program uses no audition or Standard channel remapping and strictly enters then continues exact rational 48 kHz windows. Picture, Audio, Program Output, carrier packing, and scheduling form one fail-closed bundle transaction. Any author drift or execution/provider/continuity failure permanently faults the generation; close cancels software work and transfers device retirement to the App lifecycle owner. This qualification-only CPU path proves canonical software semantics, not GPU residency, vendor hardware, wire output, external lock, or soak performance.
_Avoid_: Preview proxy/scale as clean feed, Viewer/monitor/ICC/Scopes/warnings in the signal, per-frame rounded Audio, independently advanced Timeline/device phases, partial A/V scheduling, retrying a faulted generation, simulated Adapter evidence presented as hardware qualification

## Relationships

- A **Reference Output Module** consumes one public Audio Program plus the canonical full-raster Program Output; it cannot consume Monitor Path processing or Viewer presentation pixels.
