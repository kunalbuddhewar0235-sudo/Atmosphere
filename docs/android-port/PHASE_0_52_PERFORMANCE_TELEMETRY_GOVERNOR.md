# Phase 0.52 — Performance telemetry and advisory governor

## Existing measurements retained

The Android Vulkan surface diagnostic already collects host frame intervals,
CPU command-record/submit duration, fence wait, image acquire, present-call
duration, optional GPU timestamp duration, and optional
VK_GOOGLE_display_timing actual-present intervals. It distinguishes host
wall-clock measurements from GPU timestamps and display timing.

Android thermal status is sampled by the activity. This phase adds a tested
advisory governor policy; available system-memory pressure is an input.

## Governor rules

- Severe Android thermal status (status 3 or higher) recommends reducing
  nonessential work.
- Available system memory below 10% recommends reducing nonessential work.
- Frame-budget decisions require an explicit guest frame budget and measured
  guest frame interval. Android display refresh rate is never treated as the
  game's native FPS.
- If GPU execution dominates CPU submission and the guest explicitly permits
  dynamic resolution, the policy may recommend reducing render scale.
- If CPU submission dominates GPU execution, it recommends reducing CPU-side
  work, not render resolution.
- An ambiguous bottleneck recommends reducing nonessential work rather than
  guessing.

## Safety boundary

This is advisory policy only. It does not alter NVN state, guest render-target
dimensions, guest cadence, CPU/GPU clocks, or Android performance modes. No
automatic DRS is enabled. The current surface stress renderer is a diagnostic
triangle, not a running Switch game; its measurements are not per-game
performance results.

## Next evidence

A real guest runtime must provide game-owned cadence, render-target extent,
GPU timing boundaries, and explicit DRS capability before applying a
recommendation to a game. Sustained-run reports should include system-memory
pressure alongside thermal readings and GPU timing.
