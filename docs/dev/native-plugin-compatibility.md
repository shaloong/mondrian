# Native plugin compatibility and qualification

See the [sprint summary](plugin-host-sprint.md) for the latest platform results,
[OpenFX](native-openfx-standard-features.md) and [VST3 / CLAP](native-audio-standard-features.md)
for the negotiated features, and [native plugin hosts](../architecture/native-plugin-hosts.md)
for execution and ownership. Each result applies to the listed workflow.
The table combines separate runs. A discovery result covers catalog admission
only. Device, native GUI and offline output have separate tests.

## Implementation boundary

The authoring Session owns edits, history and installed occurrences. Audio
uses sample positions, typed bus roles and the existing compensation plan.
CLAP values remain in plugin units and VST3 values remain normalized.
A configuration capture can stop processing before the first signal.
Resume that activated VST3 object on first entry. A later epoch follows the
fresh-entry contract. Preserve newer restart notifications when acknowledging
a captured cohort. A latency change detected after processing must withhold
the affected PCM until the matching Session installs a new plan.

OpenFX effects use the same source identities, sampling, color, working
budget and cancellation rules in Preview and Export. Source pixels are
borrowed for their action. A larger temporal range, a different device or a
change of association requires its own admission. Desktop editor ownership
and graphics interoperability are qualified per backend.

## Runtime and third-party qualification

Windows x64, Ubuntu x64 and Apple Silicon are abbreviated W, L and M.
Use local, authorized SDK samples or released binaries. Keep binaries,
activation data, projects, reference renders and third-party sources outside
the repository. Owned probes exercise contracts independently of vendor tests.

| Input | Verified conditions and limits |
| --- | --- |
| 4K EQ 2 1.0.6, VST3 and CLAP | W/L/M physical stereo, actual oversampling edit, retained output stream, latency and cold project reopen. VST3 loop recovery observed 26 → 0 samples. CLAP tests also cover parallel compensation. |
| Surge XT 1.3.4, VST3 and CLAP | W/L/M catalog discovery, compensated Note playback, mixed chains and loop tests. Scene stems on W/L. Order and reset limitations below. |
| DuskVerb 2 1.0.3, CLAP | W/L/M finite and infinite tail changes, graph and device loop boundaries. |
| Steppe Script Player 0.1.0, CLAP (headless build) | W/L/M activity of the sidechain through the Audio Routing DAG, offline and physical playback. |
| IEM MultiEQ 1.16.0, VST3 | L/M filtered surround output. M also has exact channel-order controls for 3.0, 3.1, 5.1 and 7.1 with an owned fixture and MOV/WAV publication. |
| SDK AGain and AGain Simple, VST3 | W/M Simple and L AGain, actual controller meter and PCM, realtime and offline. Five prepared SDK blocks showed zero Rust host allocator operations. This excludes foreign heaps and first-use costs. |
| SDK mda DX10 3.8.0.0, VST3 | W/L/M program changes, Note processing, state and varying block lengths. M includes 44.1 and 48 kHz. |
| SDK ADelay 3.8.0, VST3 | L, 48 kHz stereo offline, zero and 1/64 delays, 64/17/47 partitions against a ring-buffer oracle. |
| Sine Test Tone 0.1.0, VST3 | W/L, input-free generator, 48 kHz mono and stereo, 1 kHz PCM and reconstruction. |
| SeqVerse 1.1.0 and Stochas 1.4.0, CLAP | Generated Note routes into DX10, including nested placements. Validate silent intervals, seek and replay against the authored score. |
| Ring Out, CLAP | W mono/stereo, project and export. L native GUI, 20 repetitions with three editor cycles each, 48 kHz stereo gain PCM. |
| ZamCompX2 4.5.0 | W CLAP state restoration, project playback, pause/resume, seek and PCM24 export. VST3 has separate limited processing evidence. |
| OpenFX-Misc Invert and Shuffle | W/L/M CPU Filter, scoped RGB/Alpha/RGBA negotiation and pixel checks. Invert with a General Half-emission probe covers Preview and Timeline Export. |
| OpenFX-Misc Dissolve 1.0 | W/L/M Transition install, timeline creation, seek, save/reopen and queued Float32 EXR. Midpoint is 32×32 RGBA with exact [0.5, 0.5, 0.5, 1]. |
| OpenFX-Misc Transform | W/L/M v1.0 spatial and interaction cases. Test v1.1 DrawSuite separately from legacy overlay drawing. |
| OpenFX-Misc temporal sampling (TimeBlur 1.0) | W/L/M CPU temporal requests, missing input, seek and cache revisit. See performance limits below. |
| SDK Basic, Custom 2.0 and Retimer | CPU image ownership, held Bytes keys and project reopen, and finite retimed source sampling. Retimer working-frame and EXR coverage on W/L. |
| Blackmagic Gain 1.0 SDK sample | OpenCL buffer operations on W/L/M and Metal on M. Measure transfers, validate same-device ownership, compare pixels and exercise failure recovery independently. |
| BitCrush 1.0, OpenFX | W CPU Float32 Filter, parameter edits, graph execution and instance retirement. |

### OpenFX general Memory Suite V1

W/L/M passed aligned allocation, invalid descriptor rejection, cross-thread
free and rollback with the SDK Basic sample. Linux sanitizer checks confirmed
retirement of outstanding allocations. Separate allocations also reproduced
when only loading the external Misc module and enumerating plugins, before
any host action. Keep module-only controls for leak attribution.

## Reproducing the gates

Build the matching Product and both workers following [testing](testing.md)
and [native dependencies](ci-native-dependencies.md). Point
`MONDRIAN_VST3_TEST_HELPER` and `MONDRIAN_CLAP_TEST_HELPER` at the audio
worker, and `MONDRIAN_OPENFX_TEST_HELPER` and `MONDRIAN_OPENFX_WORKER_PATH` at the OpenFX worker. Run explicit
ignored tests serially. Confirm the intended test ran, output matched and
all native owners settled. For example, with the two released EQ modules in
`MONDRIAN_DUSK_EQ_CLAP` and `MONDRIAN_DUSK_EQ_VST3`:

```sh
cargo test --locked -p mondrian-export --lib matches_reference_host_pcm -- --ignored --nocapture --test-threads=1
```

Set `MONDRIAN_DUSK_EQ_REAPER_REFERENCE` to the directory containing the
independent REAPER 7.86 renders `CLAP.wav` and `VST3.wav`. Use 48,000 stereo
frames at 48 kHz with
[0.125, −0.0625] at zero-based offsets 173, 12739 and 34907 and silence
elsewhere. Render at unity with 4× oversampling, no tail, normalization,
fades or dither. Compare all unshifted frames within one PCM24 step. This
one-second control is separate from the 60-second performance workload.

On W/L/M the default single-output VST3 and CLAP renders each matched all
48,000 frames within one PCM24 step. Explicit 1× VST3 with two outputs also
passed. A latency notice can arrive after preroll even when the delay stays
at 26 samples. After the required activation cycle, use the committed
component for one entry under the [restart contract](../architecture/native-plugin-hosts.md).
Creating another instance here repeated the first-block notification.

For `native_reprepare::`, point `MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN` and
`MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN` at the matching sidechain fixtures.
Set `MONDRIAN_EXPORT_TEST_TEMP_ROOT` and the process temporary directory
to the same empty directory. Run serially. The cases distinguish restart
before publication from later topology changes. Keep full-block mixed-width
coverage. Short blocks can hide a stereo clear of a mono output slot.

For the OpenFX-Misc temporal control, use the original Natron release bundles
(Windows 2.3.16-beta3, Ubuntu 2.5.0, Apple Silicon 2.6.0-alpha1). The channel
parameter IDs depend on the build. Verify the descriptor before binding.

For device editing, use a visible desktop and physical stereo output. Provide
`MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH` and a fresh
`MONDRIAN_NATIVE_WINDOW_RESTART_CUE` path. Run the App library tests
`playback_published_vst3_eq_native_editor_edit_inside_loop` and
`playback_published_clap_eq_editor_edit_reprepares_active_device` separately.
Wait for the cue, focus the editor and switch oversampling from 4× to 1×.
Verify author state, device continuity, archive reopen and first PCM.
The VST3 test exercises a loop. The CLAP native-edit case uses continuous
playback with a five-second dwell. Its looped Rack test is separate.

For native image controls, see the [OpenFX fixtures](../../tests/openfx_reference/README.md).
Set `MONDRIAN_OPENFX_DISSOLVE_BINARY` to the binary inside the released bundle.
The standard transition parameter remains host-owned. An exact reassertion
of its [0, 1] display range succeeds without a write or notification.
Changed values and reset attempts must still fail.

## Open issues and integration constraints

- Surge XT 1.3.4 CLAP can leave a voice audible after reset and before the
  next Note. A direct ABI control reproduced the failure. Use separate tests
  for strict silence and the qualified VST3-first mixed chain.
- Airwindows Consolidated CLAP 1.2026.341 failed all three Windows cold
  restores on invalid defaults before PCM. The same version passed on L.
  M was tested with 1.2026.333. Avoid substituting a default value.
- Linux SDK AGain has a Cairo crash with the shipped GUI dependency. A
  different GUI build passed repeated attachment. Higher-resolution X11
  reopen and keyboard editing remain limited. The original CLAP GainPlugin's
  non-global parameter address is rejected for a global edit.
- SDK sample-accurate gain automation has a direct SDK mismatch on the
  tested build. Retain the original event offsets. Constant gain and bypass
  checks have separate coverage.
- Opaque state admission is 128 KiB per native state. A 96 KiB CLAP fixture
  passed capture, fresh restore, corrupt-tail rejection and PCM on W/L/M.
  Larger payloads need bounded transport and a new resource check.
- CPU multi-frame temporal preview can miss real-time delivery. The 720p25
  export control uses 32 Float32 RGBA ZIP16 images, two samples and identical
  temporary storage. Separate decode, conversion, rendering and encoding
  before attributing elapsed time. Keep adaptive and fixed resolution apart.
- Windows software deadlines remain sensitive at eight frames. Compare
  equal block sizes and include setup and publication when timing complete
  exports. The 128-frame CLAP external control varied across runs and cannot
  establish parity. See the [performance summary](plugin-host-sprint.md#performance-and-deferred-boundaries).

Record reproducible conditions, current outcomes and outstanding limits.
Keep intermediate build logs, traces, machine paths and comparison artifacts
outside tracked documentation.
