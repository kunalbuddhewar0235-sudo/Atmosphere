# Phase 0.98 — Android performance-governor sample validation

## Finding

The advisory governor checked that CPU/GPU timing samples were finite, but accepted negative values. A negative CPU duration could make an ordinary GPU duration appear dominant and recommend render-scale reduction despite invalid measurement data. A negative thermal status was also treated as a valid cool sample.

## Change

- Reject a negative Android thermal status as an invalid sample.
- Use CPU/GPU timings for bottleneck classification only when both are finite and non-negative.
- Fall back to nonessential-work reduction when component timing is invalid rather than deriving a false bottleneck.
- Add unit tests for negative CPU, GPU and thermal samples.

## Device policy

Recommendations remain advisory. The governor does not force 90/120 FPS, change game-native cadence, override guest resolution, or adjust clocks. Guest frame cadence remains independent from Android display refresh.
