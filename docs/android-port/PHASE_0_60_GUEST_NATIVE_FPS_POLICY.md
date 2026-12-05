# Phase 0.60 — Guest-native frame-rate policy

## Decision

Peanuts Atmosphere does not target 90 FPS or 120 FPS as runtime performance goals. The guest title's verified native cadence is the target. The runtime must not unlock a title, multiply its simulation rate, synthesize frames, or claim extra FPS from host submission throughput.

Examples of title cadence profiles include 30, 40, 45, 50, and 60 FPS, including rational rates such as 30000/1001. These are examples, not assumptions about a particular game. A cadence may be used only when obtained from authoritative guest/title evidence.

## Host display policy

- Leave Android display mode under system/user control; do not request a runtime-specific 60 / 90 / 120 Hz mode.
- Detect and report the active Android display refresh rate and supported modes for diagnostics.
- Treat host refresh as a presentation clock, not as the guest simulation clock or a source of guest FPS.
- Preserve native guest resolution. Do not add dynamic resolution scaling or frame generation merely to chase a host refresh target.
- Start with Vulkan FIFO as the correctness-oriented presentation baseline. MAILBOX remains experimental and must be justified by measured on-screen presentation behavior, not CPU submission throughput.

## Scheduling and presentation integration

GuestFrameCadenceAccumulator remains a tested scheduling primitive only. It must not be connected to live presentation until the runtime has:
1. an authoritative guest frame-boundary event;
2. verified title cadence (including rational numerator/denominator where needed);
3. a defined owner for guest simulation, GPU completion, and Vulkan present;
4. tests proving no guest simulation steps are skipped, duplicated, or accelerated by host refresh.

When integrated, presentation may repeat the newest completed guest frame across host refreshes as required by the display cadence, but it must not invent a new guest frame. A guest cadence faster than host refresh must not silently change guest simulation timing.

## Diagnostics

The Android Vulkan triangle benchmark is host-only. It can compare FIFO and MAILBOX at the system-current display refresh, measure host CPU/GPU/present telemetry, and report thermal/memory state. It cannot establish Switch game FPS, guest frame pacing, or game compatibility.

The app's present-mode comparison holds the system-current display mode constant and compares FIFO with MAILBOX only. It does not sweep 60 / 90 / 120 Hz targets. Active and supported display refresh rates remain diagnostic metadata.

## Acceptance criteria

- No runtime UI or benchmark requests a 90 / 120 FPS game target.
- No runtime code forces Android display refresh modes for the benchmark.
- Guest-native cadence remains explicitly unavailable until an authoritative guest frame producer exists.
- Native resolution is preserved; no frame generation or FPS unlocking is introduced.
- FIFO remains the baseline until on-device actual-presentation telemetry demonstrates a better alternative.
