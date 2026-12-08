# Phase 0.91A — Vulkan presentation telemetry reliability

## Objective

Make host presentation diagnostics accurately distinguish:

- successful `vkQueuePresentKHR` requests;
- host render-loop intervals;
- GPU execution timestamps;
- records returned by `VK_GOOGLE_display_timing`;
- actual presentation timestamps supplied by the presentation engine.

None of these host metrics is guest-game FPS.

## Implementation

The Android surface report now:

- names the successful queue-present count `presentRequestsSubmitted`;
- identifies that count as successful `vkQueuePresentKHR` requests, not confirmed displayed frames;
- reports render-loop intervals under explicit `renderLoopInterval*` fields;
- retains the old `frameInterval*` fields as compatibility aliases;
- uses benchmark schema `peanuts-atmosphere-vulkan-present-mode-comparison-v2`;
- processes records returned by `VK_INCOMPLETE` before requesting the remaining batch;
- bounds retries for an incomplete timing read and reports retry exhaustion;
- drains based on raw records read, including records whose `actualPresentTime` is zero;
- counts duplicate present IDs separately;
- keeps actual-presentation intervals unavailable when no non-zero actual timestamps are returned.

The benchmark UI also labels present requests and host render-loop intervals explicitly.

## Interpretation

- `presentRequestsSubmitted` is not the number of displayed frames.
- `renderLoopInterval*` measures host wall time through acquire, submit and present calls; it is not actual display cadence.
- `presentationTimingRecordsReturned` counts unique returned present IDs, including records with zero `actualPresentTime`.
- `actualPresentationTimestampSamples` counts records with a non-zero `actualPresentTime`.
- Missing records or zero actual timestamps are unavailable presentation evidence, not zero FPS.
- Present-ID gaps alone do not prove dropped display frames.
- MAILBOX may omit timing records for images that were not displayed, or return records with zero actual and earliest presentation times. Displayed images should still be measured only from valid actual timestamps.
- Query counts and read counts are reported separately. Count-query totals are cumulative poll observations, not a deduplicated count of unique display events.

## Device-specific observation

The uploaded A059 report measured FIFO actual presentation intervals close to the 60 Hz refresh cycle. MAILBOX submitted many more requests but returned no actual-presentation timing records. This is insufficient evidence to compare displayed-frame smoothness or latency for MAILBOX.

The runtime must not convert MAILBOX submission throughput into displayed FPS.

## Validation gate

1. Host-native regression suite and Android ARM64 build pass.
2. The surface benchmark completes both FIFO and MAILBOX configurations without Vulkan errors.
3. The v2 JSON distinguishes present requests, render-loop intervals, timing records, valid actual timestamps, query failures and incomplete-read retry exhaustion.
4. Missing timing remains unavailable in the exported report.
5. Repeat on the Nothing A059 and compare raw JSON, not only the UI summary.

## References

- Vulkan `vkGetPastPresentationTimingGOOGLE`: https://docs.vulkan.org/refpages/latest/refpages/source/vkGetPastPresentationTimingGOOGLE.html
- Vulkan `VkPastPresentationTimingGOOGLE` / MAILBOX semantics: https://github.khronos.org/Vulkan-Site/spec/latest/chapters/VK_KHR_surface/wsi.html
- Android Vulkan frame-pacing guidance: https://developer.android.com/games/develop/vulkan/frame-pacing-extensions

## Explicit limitations

This remains a host Android Vulkan surface test. It does not measure Switch guest frames, and MAILBOX telemetry availability is driver-dependent. `VK_KHR_present_wait2` is not substituted for actual-present timestamps: its wait completion is not a precise time-to-light signal.
