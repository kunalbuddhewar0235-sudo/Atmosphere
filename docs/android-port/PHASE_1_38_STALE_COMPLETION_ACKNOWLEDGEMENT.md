# Phase 1.38 — Stale completion acknowledgement across reset

## Scope

Make synchronization completion identifiers safe across guest-session resets and verify that an acknowledgement copied from an earlier session cannot consume a later session's completion.

## Bug found and corrected

The Phase 1.37 completion sequence allocator correctly refused to wrap after `UINT64_MAX`, but `GuestProcessSyncRuntime::reset()` restarted the sequence at one. A caller that had copied a completion before reset could therefore later acknowledge a new completion with the same sequence value.

The production scheduler normally peeks and acknowledges while holding the executor's scoped synchronization lock, so its ordinary delivery path is serialized. The runtime API nevertheless allowed sequence reuse across reset, making stale acknowledgements unsafe for other valid callers that retain a completion value between scoped calls.

The runtime now treats completion sequence IDs as runtime-lifetime identifiers:

- Reset still clears pending waits, waiter links, and queued completions.
- Reset no longer rewinds `nextCompletionSequence_`.
- Sequence zero remains permanently exhausted across reset.
- Acknowledgement rejects sequence zero and accepts only the exact current queue-front sequence.
- A completion copied before reset cannot match a later completion from the same runtime instance.

This keeps the ID check constant-time and adds no container, lock, or handle-table capacity.

## Regression coverage

The native `guest_process_sync_runtime_test` suite now verifies:

- An exhausted completion sequence remains exhausted after reset.
- Reset still clears pending waits, reverse waiter links, and queued completions.
- A completion with sequence one is copied but deliberately left unacknowledged before reset.
- A later wait in the same runtime instance receives sequence two.
- Attempting to acknowledge the new completion with the stale sequence one is rejected and leaves sequence two queued.
- Acknowledging the exact current sequence succeeds once.
- Existing maximum-sequence, immediate-wait, out-of-order, and 128-waiter stress tests continue to apply.

## Performance and device constraints

- Sequence validation is constant-time integer comparison.
- No new runtime containers or handle slots are added.
- Existing bounded completion storage and reserved-slot accounting are unchanged.
- The owner executor's per-instance serialization boundary remains unchanged.
- No CPU affinity, device-specific ISA, resolution override, or FPS override is added.
- This is host-side lifecycle correctness evidence, not on-device contention or commercial Switch game compatibility evidence.

## Validation gates

Phase 1.38 is complete only when the unified Android workflow passes the Dynarmic host tests, complete native C++ regression suite, Android unit tests and lint, main ARM64 APK build/verification, isolated ARM64 CPU-smoke APK build/verification, and artifact uploads. Nothing Phone 3a device testing remains a separate validation step.
