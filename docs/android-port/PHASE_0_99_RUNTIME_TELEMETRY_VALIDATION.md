# Phase 0.99 — runtime telemetry sample validation

## Finding

The advisory performance governor accepted a zero P95 frame interval as a healthy cadence and accepted negative CPU/GPU timing values as valid bottleneck measurements. Invalid Android thermal status values could also be misclassified as severe heat.

## Change

The governor now accepts Android thermal statuses only in the defined 0–6 range, requires a strictly positive measured frame interval, and uses CPU/GPU bottleneck comparisons only when both timings are finite and strictly positive. Invalid or incomplete samples return an insufficient-timing recommendation rather than a false healthy/bottleneck classification.

## Device policy

The governor remains advisory. It does not force 90/120 FPS, change guest cadence, or change resolution. Existing DRS advice is emitted only when valid CPU/GPU timing samples exist and the guest has declared DRS support.

## Regression coverage

Added tests for zero frame interval, out-of-range thermal status, negative CPU timing and zero GPU timing. Existing healthy-cadence, thermal, memory-pressure and bottleneck tests remain unchanged.
