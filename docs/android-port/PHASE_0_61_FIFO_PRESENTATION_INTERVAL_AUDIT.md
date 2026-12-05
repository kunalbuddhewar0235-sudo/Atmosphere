# Phase 0.61 — FIFO presentation interval integrity audit

## Scope

Correct the interpretation of `VK_GOOGLE_display_timing` samples in the Android
Vulkan surface diagnostic. This phase does not change present mode, swapchain
image count, guest cadence, or runtime refresh-rate policy.

## Source finding

The prior implementation sorted all non-zero `actualPresentTime` values and
computed an interval between every pair of adjacent returned timestamps.
However, the same report also showed large gaps in `presentID` values. An
interval spanning missing IDs is not a single display-refresh interval: it
covers multiple submitted present requests whose timing records were not
returned by the driver.

Consequently, the old `actualPresentIntervalP50/P95/P99` fields could
misrepresent sparse telemetry as a sequence of consecutive displayed-frame
intervals. The long P95 values in the 120 Hz report (about 91.9 ms) cannot be
attributed to compositor stalls from those samples alone.

## Change

The native report now retains each non-zero actual presentation timestamp
paired with its `presentID`, then sorts by ID:

- `actualPresentIntervalSamples` and the existing
  `actualPresentIntervalP50/P95/P99/MaxMs` fields include only pairs whose
  IDs are consecutive.
- `actualPresentIntervalsSkippedDueToIdGaps` counts submitted IDs between
  adjacent returned samples that were not represented by timing records.
- `actualPresentObservedGapIntervalSamples`,
  `actualPresentObservedGapIntervalP50Ms`, and
  `actualPresentObservedGapIntervalP95Ms` separately describe elapsed time
  between returned records when their IDs are not consecutive. These are
  explicitly observation-gap intervals, not frame intervals.

The query cadence remains 100 ms in this phase. That avoids changing the
benchmark's polling overhead while fixing the interval semantics first.

## Existing independent latency signals

The native loop already measures fence wait, image acquisition, CPU command
record/submit, GPU execution timestamps, and queue-present call durations.
Their P50/P95/P99 values should be read alongside the corrected consecutive-ID
presentation intervals. A long acquire or fence wait is a host-side wait
signal; a long observed timing gap is not enough to identify its cause.

## Validation

1. Build both Android CI workflows for this commit.
2. Run the FIFO/MAILBOX current-refresh comparison at 120 Hz on Nothing A059.
3. Confirm the new JSON fields are present.
4. Confirm consecutive-ID interval sample count plus observation-gap sample
   count does not exceed the number of timestamp samples minus one.
5. Compare consecutive-ID interval percentiles with acquire, fence-wait,
   CPU-submit, and present-call percentiles.
6. Keep MAILBOX actual-presentation telemetry unavailable when it returns no
   timestamps. Do not infer displayed FPS from its submission rate.

## Decision gate

FIFO remains the correctness baseline. Do not change MAILBOX default status,
guest-native FPS policy, or connect the guest cadence accumulator based on
this host-only diagnostic.

## Limitation

Even a consecutive `presentID` timestamp interval is evidence about the
presentation timing records returned by the driver, not an independent
physical display capture. This benchmark remains a synthetic Android Vulkan
triangle test and does not measure Switch game FPS.
