# Phase 0.53 — Guest-owned frame telemetry seam

## Repository audit

The current Android Vulkan surface loop is a host diagnostic renderer. The
current `GuestDrawRuntime` accepts bounded mapped pushbuffers, validates
supported Maxwell draw state, and snapshots guest buffers. It is not yet a
guest scheduler or a live game execution loop: it does not own guest frame
boundaries, NVN render-target lifecycle, or real per-title presentation
profiles.

For that reason this phase adds an explicit guest instrumentation API and
regression coverage. It does not label the synthetic triangle's host timing as
guest timing and does not claim that live game telemetry is available.

## New instrumentation

`guest_frame_telemetry.h` provides a bounded, caller-serialized collector.
The future guest scheduler/renderer must explicitly call:

1. `beginFrame(profile, steady_clock_timestamp)` at a guest frame boundary.
2. `recordCpuSubmit(milliseconds)` around guest draw recording/submission.
3. `recordGpuExecution(milliseconds)` with a valid GPU timestamp duration
   for the guest work (not fence wait or submit-to-completion wall time).
4. `endFrame(timestamp)` at the end of that guest frame.

The profile carries guest render width/height, rational target FPS, and an
explicit per-title dynamic-resolution capability. Frame interval is measured
start-to-start from guest frame boundaries. The collector keeps a bounded
rolling sample window and reports P50 frame interval and P95 frame, CPU-submit,
and GPU-execution measurements.

No Android refresh rate, host surface extent, guessed FPS, or synthetic
benchmark timing is accepted as a substitute. Missing GPU samples remain
missing; they are not estimated from CPU or fence timing.

## Governor mapping

The snapshot exposes the exact inputs needed by the advisory policy:
- `guestFrameBudgetMs` from the guest's rational cadence.
- `frameIntervalP95Ms` from guest frame boundaries.
- `cpuSubmitP95Ms` and `gpuExecutionP95Ms` from explicitly scoped guest work.
- `dynamicResolutionSupported` from the guest title/profile contract.

A caller may map these fields to `PerformanceGovernor.Input`. The governor
remains advisory-only. It must not change game resolution or cadence, clocks,
or Android performance modes.

## Validation

The host-native test covers invalid profiles, frame lifecycle, start-to-start
cadence, guest extent/cadence preservation, explicit DRS capability, missing
and present timing samples, bounded history, and reset behavior. Both Android
CI workflows compile and run this regression test with `-Wall -Wextra -Werror`.

## Not yet implemented

This is an instrumentation seam, not a live-game integration. No actual guest
execution scheduler currently calls it. A later phase must add a real guest
frame producer and bind the collector to the NVN/render-target lifecycle and
the Vulkan guest draw submission path. Until then the Android benchmark must
continue to report host diagnostics separately, and the governor must continue
to return insufficient guest timing for synthetic-only runs.
