# Plugin host engineering sprint

The sprint covers production workflows for OpenFX, VST3 and CLAP on Windows,
Ubuntu and Apple Silicon. Read support claims at the scope of the actual
workflow, plugin version, platform and performance conditions.

| Reference | Use it for |
| --- | --- |
| [Native plugin architecture](../architecture/native-plugin-hosts.md) | Discovery, isolation, adapters and render ownership |
| [Audio pipeline](../architecture/audio-pipeline.md) and [native audio lanes](../architecture/audio-native-lanes.md) | Routing, transport, latency, state and threads |
| [VST3 and CLAP capability matrix](native-audio-standard-features.md) | Core workflows and extension support |
| [OpenFX capability matrix](native-openfx-standard-features.md) | Contexts, actions, suites, image formats, Interact and GPU interoperability |
| [Compatibility and qualification](native-plugin-compatibility.md) | Actual plugin versions, test entry points, platform results, timings and known limits |
| [Testing](testing.md) and [native dependencies](ci-native-dependencies.md) | Build and test prerequisites |

## Shared execution contracts

- The Session owns authored parameters, transactions, history and installed
  occurrence identities. An adapter can submit observations or proposals
  through that authority. State restore and preparation retain their
  format-specific order and threading rules.
- VST3 and CLAP share the typed Audio Routing DAG, exact sample time and
  compensation model. The adapters preserve native bus roles, event
  semantics, normalized VST3 values and plain CLAP values.
- OpenFX uses the existing Effects graph, Renderer and Cache. Preview and
  Export use the same image, time and color semantics. Each invocation
  carries its actual context, sampling, dependencies and cancellation.
- Native calls run on the appropriate owner thread or supervised worker.
  Image loans, callbacks, editor objects and GPU resources follow their
  owner's lifetime. Each GPU backend qualifies its own synchronization,
  transfer and device-recovery path.

## Acceptance

For each slice, run the ordinary regressions for the changed owner and the
affected cross-module tests. For a native case use the normal Product
worker, drive the public workflow and check its output and process exit.
Keep the plugin version, platform, workload and outcome needed to repeat
the result in the compatibility report. Progressive preview, working-frame
output, published export, software PCM and physical-device playback each
prove a distinct boundary.

Compare performance with the same plugin, input, output quality and
workload. Record what the timing includes. A CPU or virtual-device case
supports the measured path. Physical devices, other backends and other
platforms each require their own evidence.

Update the relevant matrix and the sprint ROADMAP after acceptance. Use
Conventional Commits and keep reproducible fixtures and concise results
with the existing test and qualification records.

## Current qualification (2026-12-18)

The tested binaries used audio worker 59 and OpenFX worker 122. The
capability matrices above describe the negotiated surface.

| Format | Verified workflows within the recorded conditions | Remaining limits |
| --- | --- | --- |
| VST3 | Discovery; component/controller and native state; routed effects and instruments; bus, sidechain, surround, Note/parameter queues, automation, latency and repeatable PCM; actual GUI edits during device playback on all three platforms | Optional/articulation interfaces and vendor-specific restrictions remain |
| CLAP | Discovery; native state; effects and instruments; port configuration, Note events, parameters, transport, timer and editor ownership; latency restart, tail and actual GUI edits during device playback on all three platforms | Selected unreleased or vendor-dependent behavior, large state and broader extension coverage |
| OpenFX | Real CPU Filter and temporal access, selected Generator/General/Transition/Retimer cases, effective RoD/ROI, image loans, Float32/Half and components; native OpenCL buffers on three platforms, Apple M4 Metal, associated HDR working-frame and output contracts on DX12, Vulkan and Metal | Native GPU interoperability is capability-scoped; wider contexts, overlays and pixel layouts require their own qualification |

The representative workflows above are Verified under their test conditions.
The broader format capability remains Partially Supported. Code paths with
only ABI, owned-fixture or finite graph tests are Implemented — Not Fully
Verified at the untested product boundary. Explicit Unsupported examples
include VST3 native Wayland and host transport-control, CLAP host
audio-ports-config notifications and selected draft extensions, and OpenFX
native OpenGL/CUDA render interoperability. No outstanding external
blocker prevents the scoped three-platform gates. Unavailable optional
services and specific failed vendor cases remain in the detailed matrices.

The native controls exercise the normal Product workers with published
4K EQ 2 1.0.6, Surge XT 1.3.4, SDK AGain/DX10 and OpenFX-Misc Invert.
The December 19 follow-up verified the default EQ's single-output export
on all three systems after fixing repeated VST3 first-block restarts.
See the [PCM controls](native-plugin-compatibility.md#reproducing-the-gates).
IEM MultiEQ 1.16.0 has real surround output evidence on Ubuntu and
Apple Silicon, with the latter also passing MOV/WAV and exact channel-order
gates. Owned fixtures additionally cover 96 KiB state and cold activation
latency, including mixed restart notices. Discovery and owner retirement
are part of these checks.

### Workspace and physical-device gates

| Ordinary tests, current affected libraries | Windows | Ubuntu | Apple Silicon |
| --- | ---: | ---: | ---: |
| App | 3352 | 3336 | 3340 |
| Audio | 1090 | 1043 | 1048 |
| Export | 348 | 349 | 350 |
| Media | 739 | 726 | 726 |
| Platform | 37 | 35 | 27 |

All tests listed passed; the Windows Platform job also passed a separate
exact rerun with settled descendants after an outer observation failure.
The additional 25 unchanged libraries passed the preceding workspace
regression on each system. All 30 library artifacts built for the current
candidate. Four focused cold-start/physical Rack controls and 10–11 real
plugin or image gates passed per system. These counts exclude ignored tests.

For the released EQ's actual oversampling edit during playback, the
physical device remained on its original stream with zero underruns and
changed latency/PCM. Windows passed VST3/CLAP with 2710/1828 callbacks,
Ubuntu with 1344/1076 and Apple Silicon with 6098/4602. The Apple Silicon
VST3 run passed after focusing the real editor and editing its native
control, with lookahead 26 to 0 samples, generations 6 to 8, 120 ready
synthetic video frames and the original archive-close/reopen PCM checks.
The Apple Silicon run used additional test-only error reporting with
the original assertions and deadline.

Earlier matched three-platform physical stereo tests sustained four
native owners for five minutes at 48 kHz with 150 loop wraps and no
underruns or substitutions. Ubuntu additionally sustained six owners
for ten minutes and 300 wraps under the recorded private device setup.

### Performance and deferred boundaries

- With the same released EQ, 60-second 48 kHz stereo and a common
  512-frame block on Ubuntu, median process wall time was
  2.668 s CLAP and 2.568 s VST3. Both were about 18% above the matched
  external baseline.
  The wet PCM matched within one PCM24 step. The default larger Mondrian
  block was measured separately. Eight-frame Windows software deadlines
  remain sensitive to host scheduling overhead.
- CPU multi-frame temporal preview and export remain an optimization
  target. The comparable Ubuntu 720p25 Float32 RGBA ZIP16 32-frame case
  took 4.335 s in the accepted baseline, about twice the external reference. An
  isolated optimization reached 4.221 s with maximum absolute pixel
  difference 1.79e-7. It was not integrated. Future work should target
  reuse of time-dependent source frames and distinct decode, conversion,
  rendering and publication costs (TimeBlur).
- Native state larger than 128 KiB requires a resource carrier with an
  explicit ownership and admission budget. Native GPU interoperability
  and fully associated planar composition need independent backend
  qualification. Optional extensions and a wider third-party corpus
  should be tested at their negotiated boundaries.
- The compatibility report retains confirmed vendor restrictions,
  including published Surge XT CLAP reset/early Note, Windows Airwindows
  CLAP invalid default state, selected Linux native editor cases and
  SDK Cairo instability. These require general specification-aligned
  fixes or explicit capability negotiation with a reproducible test.

The scoped sprint qualification is complete on the isolated candidate.
Deferred performance, wider vendor and extension work can now proceed
against the recorded workloads and existing execution contracts.
