# Phase 0.92 — Guest-cadence-paced present-mode comparison

## Purpose

Phase 0.92 improves the Android Vulkan present-mode diagnostic using the Phase 0.91M renderer lifecycle validation as its base. FIFO remains the production/default policy. FIFO and MAILBOX are compared using the same explicitly configured benchmark cadence.

The cadence is entered by the tester to match the frame rate under investigation. It is not read from a live Switch title and is not a live guest-frame-cadence connection.

## Frame pacing

- The diagnostic prompts for an integer cadence in FPS.
- Its initial value is at most 60 FPS; the accepted value cannot exceed the current Android display refresh rate.
- FIFO and MAILBOX receive the same pacing target.
- Native scheduling uses absolute steady-clock deadlines with rational nanosecond accumulation to avoid long-term rounding drift.
- Late deadlines are skipped rather than submitting bursts to catch up.
- The Android display refresh target is not changed.
- Passing pacingFps=0 preserves unpaced behavior for non-comparison tests.

## Presentation telemetry

- VK_GOOGLE_display_timing records are drained after each successful present request, rather than at the previous 100 ms polling interval.
- The report distinguishes present requests, unique timing records and nonzero actual-present timestamps.
- It reports record/timestamp coverage percentages, unreturned requests, missing present IDs, zero timestamps, duplicate IDs, query/read failures, incomplete drains and timing-poll cost.
- Integrity labels include unavailable functions/records, query/read errors, incomplete drain, partial coverage and complete record coverage.
- Validation passes only when record coverage is complete, nonzero timestamp coverage is at least 99%, and collection errors/retry exhaustion are absent.
- Frame-start interval percentiles are measured separately from time spent acquiring, recording, submitting and presenting a frame.
- Successful vkQueuePresentKHR requests are not described as confirmed displayed frames.

## CI validation

CI compiles and runs a dedicated C++ cadence-schedule test for 30, 50, 60, 120 and 30000/1001 FPS deadline accumulation, plus invalid-rate rejection. Existing host regressions, Android unit tests, lint and ARM64 APK build remain enabled.

## On-device acceptance

1. Install version 0.76.0.
2. Start the present-mode comparison and enter the game's native FPS to investigate (for example, 30 or 60).
3. Keep the device's current display refresh setting unchanged.
4. Save the v3 benchmark JSON.
5. Confirm both runs carry the same requestedGuestNativeCadenceFps.
6. Compare paced frame-start intervals against the target interval and review actual-present timing coverage.
7. Treat all timing statuses other than COMPLETE_RECORD_COVERAGE as unvalidated telemetry, not zero FPS and not automatically a mode failure.

## Limitations

The benchmark still renders a synthetic Vulkan triangle. The selected cadence is a tester-supplied stand-in, not live guest telemetry. It does not prove Switch game compatibility, NVN rendering, Horizon services, or physical display scanout beyond the driver-provided timing records. FIFO remains the recommended default until repeated paced measurements establish a genuine presentation benefit for MAILBOX.
