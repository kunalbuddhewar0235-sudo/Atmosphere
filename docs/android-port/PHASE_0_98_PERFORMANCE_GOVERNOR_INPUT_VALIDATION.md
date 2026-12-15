# Phase 0.98 — Android performance-governor sample validation

## Finding

The advisory governor previously checked CPU/GPU timing values for finiteness but did not reject negative durations. A negative CPU sample could make an ordinary GPU duration appear dominant and incorrectly recommend render-scale reduction. A negative thermal status could also be treated as a valid cool sample.

## Change

- Reject a negative Android thermal status as an invalid sample.
- Use CPU/GPU timing values for bottleneck classification only when both are finite and non-negative.
- Fall back to reducing nonessential work when the frame budget is missed but component timing is invalid.
- Add unit tests for negative CPU, GPU and thermal samples.

## Device policy

Recommendations remain advisory. The governor does not force 90/120 FPS, change game-native cadence, override guest resolution or adjust clocks. Guest frame cadence remains independent from Android display refresh.
