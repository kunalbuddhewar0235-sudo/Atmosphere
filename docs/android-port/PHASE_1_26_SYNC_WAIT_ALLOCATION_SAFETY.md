Phase 1.26 — bounded WaitSynchronization allocation safety

## Scope

This phase hardens the Android host-side guest synchronization bridge. It does not claim a complete Horizon synchronization implementation or change verified SVC result values.

## Findings

WaitSynchronization had heap-allocation points around handle decoding, object resolution, waiter notification, timeout expiry, and completion queuing. Allocation failure could escape the SVC handler or strand a blocked guest thread after its wait registration had been removed.

## Changes

- Pass the decoded fixed-size ABI handle array directly from the SVC bridge.
- Resolve up to MaxWaitHandles into bounded stack storage and retain resolved objects in the pending record without heap allocation.
- Reserve completion capacity for queued completions and still-pending waits before accepting a new wait.
- Publish completions before removing pending records and reverse waiter links.
- Notify waiters in registration order without copying the waiter list.
- Process timeout expiry in place without allocating a temporary thread-ID list.
- Add regressions for multiple waiters awakened by one signal, FIFO completion order, completion-capacity reservation, and simultaneous timeout expiry.

## Validation boundary

The integrated Phase 1.26 branch must pass the full host-native C++ regression suite, Android unit tests/lint, native ARM64 APK build, APK verification, and isolated ARM64 smoke APK verification. Passing validates these host-side contracts only; it does not establish commercial game compatibility or equivalence to the original Horizon kernel.
