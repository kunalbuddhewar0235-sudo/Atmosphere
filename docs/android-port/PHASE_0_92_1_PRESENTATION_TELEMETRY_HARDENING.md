# Phase 0.92.1 — Presentation telemetry correctness and MAILBOX accounting

FIFO remains the default and both modes continue to use the same user-entered benchmark cadence. The cadence remains a benchmark setting, not live guest telemetry.

## Vulkan timing semantics

- FIFO is expected to return timing information for each successfully presented image.
- MAILBOX may omit a timing record for an image that is never displayed.
- MAILBOX may also return a record whose `actualPresentTime` and `earliestPresentTime` are both zero for an image that is never displayed.
- An unreturned MAILBOX request after a stable final drain is reported as unreturned-or-replaced. It is not asserted to be an exact dropped-frame count.

Reference: [Vulkan WSI specification — VK_GOOGLE_display_timing present-mode semantics](https://docs.vulkan.org/spec/latest/chapters/VK_KHR_surface/wsi.html).

## Changes

1. Present IDs advance only after `vkQueuePresentKHR` returns `VK_SUCCESS` or `VK_SUBOPTIMAL_KHR`.
2. Final timing collection waits for a 50 ms quiet window, up to 250 ms after device idle.
3. Duplicate timing records are filtered before zero-time counters are updated.
4. MAILBOX permits sparse records and zero-time not-displayed records, provided every zero-actual-time record is paired with zero earliest-present-time, every other returned record has a nonzero actual-present timestamp, and collection has no query/read errors or incomplete final drain.
5. FIFO keeps strict record coverage and at least 99% nonzero timestamp coverage.
6. Actual presentation interval percentiles include adjacent displayed timestamps even when their present IDs have gaps; separate counters retain gap detail.
7. Benchmark JSON is schema v4 and includes request-based and returned-record-based timestamp coverage, MAILBOX unreturned-or-replaced requests, known not-displayed records and final-drain results.

## CI tests

The new host regression covers complete/partial FIFO, FIFO zero timestamps, sparse MAILBOX, explicit zero timestamps, no displayed timestamps, unavailable functions, query/read errors, duplicate/invalid counts and final-drain failures.

`presentationTimingValidationPassed` means the mode-specific telemetry collection contract passed. It does not mean every MAILBOX request was displayed. The unreturned MAILBOX count is not an exact dropped-frame count. This benchmark does not prove physical scanout or Switch game compatibility.
