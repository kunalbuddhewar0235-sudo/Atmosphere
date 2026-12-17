# Phase 0.99 — reject invalid performance-governor telemetry

## Finding

The advisory performance governor accepted a zero P95 frame interval as a
healthy cadence, accepted zero-valued CPU/GPU component timings as valid
bottleneck evidence, and allowed thermal-status values above Android's
defined range to be interpreted as severe heat.

## Change

- Accept thermal status only in Android's defined 0–6 range.
- Require a strictly positive P95 guest frame interval before treating cadence
  as measured or healthy.
- Use CPU/GPU bottleneck comparisons only when both values are finite and
  strictly positive.
- Return an insufficient-timing recommendation for corrupt or incomplete
  samples rather than infer a healthy cadence or a bottleneck.

## Device policy

The governor remains advisory. It does not force a 90/120 FPS mode, alter
native guest frame cadence, or alter clocks. Render-scale recommendations
remain conditional on guest-declared dynamic-resolution support.

## Regression coverage

Added cases for zero frame interval, thermal statuses below and above the
Android range, negative CPU timing, and zero GPU timing. Existing tests for
valid cadence, severe thermal status, memory pressure, and supported
bottleneck advice remain in the same suite.
