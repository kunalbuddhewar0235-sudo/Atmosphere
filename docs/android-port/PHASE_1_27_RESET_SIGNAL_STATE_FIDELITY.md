Phase 1.27 — ResetSignal readable-event state fidelity

## Finding

The Android sync bridge accepted ResetSignal on an unsignaled ReadableEvent and returned Success. Horizon's ReadableEvent contract returns ResultInvalidState (0xFA01) when the event is not signaled. This differs from ClearEvent, which accepts either event handle and is idempotent.

## Changes

- Return the actual SVC result from the runtime's ResetSignal path instead of collapsing every failure into InvalidHandle.
- Reject WritableEvent handles for ResetSignal.
- Return InvalidState when a ReadableEvent is already unsignaled; clear it and return Success when signaled.
- Preserve Process handle acceptance pending explicit process-exit state modeling; do not infer the permanent-exit result from a generic signal bit.
- Add native regressions for unsignaled, signaled, repeated reset, wrong event capability, and ClearEvent idempotence.

## Validation boundary

This phase validates the modeled ReadableEvent ResetSignal result contract only. Process lifecycle-specific ResetSignal behavior remains limited until process state is represented explicitly.
