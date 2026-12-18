# Color commercialization: remaining qualification work

## Outstanding qualification boundaries

This September 2026 handoff records the last measured conditions for the color
workstream. Recheck each hardware path on the target system. See the
[platform matrix](platform-driver-display-qualification.md),
[endurance runbook](commercial-endurance-qualification.md) and
[capture procedure](cross-application-color-capture.md).

| Priority / ID | Remaining deliverable | Execution boundary |
| --- | --- | --- |
| P0 COL-010 | Actual HDR/P3/ICC Viewer qualification | Qualified display hardware |
| P1 COL-031 | Cold-start cancellation latency, eligible local diagnostics, complete sealed performance matrix | Local software work; full baseline needs a qualifying machine with at least 32 GiB RAM |
| P2 COL-042 | Physical SDI output qualification and bridge portability | Windows AJA 18.1.0/DeckLink API 12.0 bridges and native no-device validation implemented; hardware and other-OS qualification remain NotRun |
| P2 COL-043 | Genlock and reference-monitor qualification | Physical reference chain |
| P2 COL-044 | ANC/VANC, captions/timecode transport and broadcast QC qualification | Windows native insertion/independent raw capture implemented; physical wire readback and independent QC still require the actual rig/providers |
| P2 COL-045 | Matching independent reference frames | Exact application versions, matching contracts and independent captures |
| P2 COL-046 | Native macOS/Linux implementation and platform/driver/display matrix | Implement and execute on each target OS; Windows passes do not transfer |
| P2 COL-047 | Remaining constructor/callback/Window/Golden ownership, raw receipts, bounded verification support, capsule/loader authority, Windows smoke, route-qualified optimization guidance, 72-hour campaign and replay | Local implementation first; full campaign and independent physical qualification remain separate |

## Local conditions and regression checks

- Windows with a GTX 1050 Ti and 32 GiB passed the 30-minute audio recovery,
  dual-layer Main10 Preview and 5/30/120-minute authoring gates. The 30-minute
  4K60 Main10 accurate-seek p95 was 711,740 µs against a 500,000 µs limit.
  Keep the original physical audio cancellation budget of 50 ms separate
  from the decoder's 250 ms shutdown wait.
- Final GPU p95 was 23.448 ms at 4K60 and 51.601 ms at 8K30. Both missed the
  target. Scope reductions retain exact integer counts for every pixel.
  Use subgroups only when supported and verify the 16×16 fallback.
- Windows AJA 18.1.0 and DeckLink API 12.0 bridges passed no-device validation.
  Physical SDI, independent ANC readback, genlock and monitor qualification
  require an equipped rig. HDR and ICC discovery alone cannot qualify the
  observed display.
- External captures had scripting and settings-attestation gaps. Independently
  verify frame indices, output transfer and premultiplied alpha. Do not promote
  captures with an incomplete producer set to full color qualification.
- Retain the complete physical 72-hour campaign and independent replay as
  separate acceptance gates.
