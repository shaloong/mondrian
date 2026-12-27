# Mondrian Editing Context

Mondrian edits time-based audiovisual projects with exact authoring semantics
and explicit execution/capability evidence. This is a domain map; use the
references for the area being changed.

## Shared vocabulary and boundaries

- **Project Document** is canonical persisted author state. A .mdp ZIP contains
  manifest.json, project.json, and library/index.db; generated caches remain
  outside it. Saves capture a consistent library snapshot and durably publish a
  validated archive through mondrian-storage.
- **Authoring Session** owns atomic Project transactions, author generations,
  and bounded Undo/Redo. Persistence is an independent request. UI and AI enter
  the same authoring interface; notifications follow commit.
- **Sequence / Track / Clip** describe authored composition. Clip Content is a
  closed Media, Adjustment Layer, Nested Sequence, Solid Color, or Basic Title
  payload. References use typed IDs; entity and dependency references have
  different validation/recovery rules.
- **Timeline Time** (TimelineTime) is normalized exact rational author time
  in an explicit **Authoring Time Domain**. A **Time Transform** maps domains;
  an **Evaluation Grid** derives frame/sample coordinates with an explicit rate
  and rounding policy. Display Timecode is a display format.
- **Playback Session** owns Transport State and one active **Clock Master**.
  Device-consumed audio sample position and Synthetic Clock are distinct clock
  sources. A **Frame Demand** requests output; its terminal **Frame Delivery**
  is accepted by Playback. Viewer adapters report execution/presentation facts.
- **Prepared Visual Program**, **Compiled Effect Graph**, and **Audio Program**
  compile authored semantics for execution. Preview and Export consume the same
  semantics with their own admission, scheduling, and cache budgets.
- **Project Color Environment** owns interpretation identity; **Program Color
  Context**, **Viewer Display Policy**, and **Export Color Target** describe
  distinct stages. Reference Output consumes Program Output independently of
  Viewer presentation.
- **Sequence Output Ports** expose logical Audio Program outputs. A **Monitor
  Path** consumes them without altering exported samples; physical device
  admission is separate from program validity.
- Execution evidence reports what actually ran, including fallback,
  cancellation, failure, and resource ownership. Capability declarations and
  qualification runs have explicit scopes; they do not substitute for execution.

## Task-specific references

Detailed vocabulary and relationships live under docs/domain/; architecture
documents describe module design and flows. Search for the term or symbol first
and read the relevant entries. These references are not a required reading list.

| Area | Vocabulary and contracts | Architecture |
| --- | --- | --- |
| Authoring, time, timeline edits | [Authoring](docs/domain/authoring.md) | [Timeline](docs/architecture/timeline-model.md), [Project](docs/architecture/project-model.md) |
| Project saves, recovery, library lifetime | [Persistence](docs/domain/persistence.md) | [Persistence](docs/architecture/persistence-and-recovery.md), [Storage](docs/architecture/storage-publication.md) |
| Transport, clocks, frame admission | [Playback](docs/domain/playback.md) | [Playback engine](docs/architecture/playback-engine.md) |
| Cancellation, resources, platform contracts | [Execution](docs/domain/execution.md) | [Resource coordination](docs/architecture/execution-resource-coordination.md) |
| Decode, probe, proxies, thumbnails, waveforms | [Media](docs/domain/media.md) | [Media pipeline](docs/architecture/media-pipeline.md) |
| Preview runtime, Viewer, frame residency | [Preview](docs/domain/preview.md) | [Display](docs/architecture/display-management.md), [Render cache](docs/architecture/timeline-render-cache.md) |
| Prepared visual plans, sampling, CPU/GPU | [Rendering](docs/domain/rendering.md) | [Render pipeline](docs/architecture/render-pipeline.md), [GPU](docs/architecture/gpu-native-renderer.md) |
| Effect graphs, parameters, masks | [Effects](docs/domain/effects.md) | [Effects](docs/architecture/effect-system.md), [Effect SDK](docs/extensions/effects/README.md) |
| Extension packages, contributions, sandboxes, permissions (target) | [Extensions](docs/domain/extensions.md) | [Extension system](docs/architecture/extension-system.md), [Developer entry](docs/extensions/README.md) |
| Color interpretation, grading, OCIO | [Color](docs/domain/color.md) | [Color management](docs/architecture/color-management.md) |
| Audio routing, DSP, nesting, monitoring | [Audio](docs/domain/audio.md) | [Audio pipeline](docs/architecture/audio-pipeline.md) |
| Export, reference output, broadcast | [Delivery](docs/domain/delivery.md) | [Delivery](docs/architecture/professional-delivery.md), [Reference output](docs/architecture/reference-output.md), [Broadcast](docs/architecture/broadcast-qc-and-ancillary.md) |
| Acceptance, golden runs, endurance | [Qualification](docs/domain/qualification.md) | [Validation](docs/dev/reference-validation.md), [Endurance](docs/architecture/commercial-endurance-qualification.md) |

See [architecture overview](docs/architecture/overview.md) for crate ownership,
[module boundaries](docs/dev/module-boundaries.md) for dependency rules, and
[UI docs](docs/ui/design-system.md) for the self-hosted product surface.
Accepted architectural decisions live in [docs/adr/](docs/adr).
