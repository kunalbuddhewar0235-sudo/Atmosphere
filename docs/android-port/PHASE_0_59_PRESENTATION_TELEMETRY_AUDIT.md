# Phase 0.59 — Vulkan presentation telemetry audit

## Scope

Improve observability of `VK_GOOGLE_display_timing` without changing the
renderer, swapchain image-count policy, present-mode selection, or guest
cadence behavior. FIFO remains the correctness baseline; MAILBOX remains an
experimental host-present mode.

## Added diagnostics

The native surface report now includes:

- successful present requests for which the GOOGLE display-timing present
  metadata was attached (`presentTimingRequestsSubmitted`);
- cumulative counts reported by the timing-query count call and the largest
  reported batch (`presentationTimingReportedRecordsTotal`,
  `presentationTimingMaxReportedBatch`);
- cumulative records actually read and the largest read batch
  (`presentationTimingRecordsReadTotal`,
  `presentationTimingMaxReadBatch`);
- timing-query and timing-read failures, separately from
  `VK_INCOMPLETE` retries;
- the result of the independent refresh-cycle-duration query, including its
  VkResult name.

These counters distinguish an empty successful query from a failed query,
and distinguish records advertised by the count query from records actually
read. They do not assume that every submitted present request must appear in
every returned batch.

## Interpretation rules

- `presentTimingRequestsSubmitted` counts successful queue-present calls
  carrying the timing metadata. It is not a count of physically displayed
  frames.
- `presentationTimingReportedRecordsTotal` is the sum of count-query
  responses over polls. It is not necessarily a unique-record count because
  the query may report the same pending history at successive polls.
- `presentationTimingRecordsReadTotal` counts records returned by successful
  data reads, including records whose IDs were already seen.
- `presentationTimingRecordsReturned` remains the count of unique IDs kept
  for the summary. ID gaps are not proof of dropped display frames.
- A successful empty query means only that the extension reported no past
  timing records at that poll. It does not establish why the records were
  unavailable.
- MAILBOX returning no timing records must remain classified as unavailable
  telemetry, not as zero displayed FPS or evidence of a presentation failure.
- `refreshCycleDurationMs` comes from the swapchain timing extension and is
  reported independently from Android's active display refresh rate. A
  disagreement is a diagnostic finding, not grounds to silently substitute
  one measurement for the other.

## Device observations motivating this audit

The 2026-12-05 Nothing A059 report completed all six FIFO/MAILBOX ×
60/90/120 Hz configurations with zero Vulkan errors. The display timing
extension was advertised and function pointers were available, but MAILBOX
returned no records in all three configurations. FIFO returned substantially
fewer timing records than successful present requests. The refresh-cycle
duration reported by the extension also disagreed with Android's active
display mode in some runs.

Those observations motivate additional query accounting; they do not prove
that the driver dropped frames or that MAILBOX is faster on screen.

## Validation gate

1. Build both Android CI workflows.
2. Run the same six-configuration matrix on the Nothing A059.
3. Compare successful present requests, count-query totals, read totals,
   unique IDs, query/read failures, and refresh-cycle query VkResult.
4. Keep actual-present interval statistics unavailable when there are no
   actual timestamps.
5. Do not alter FIFO/MAILBOX policy or connect these host measurements to the
   guest frame scheduler based on this audit alone.

## Explicit limitation

This remains an Android Vulkan triangle presentation diagnostic. It does not
execute Switch guest code, render a Switch frame, or measure native game FPS.
