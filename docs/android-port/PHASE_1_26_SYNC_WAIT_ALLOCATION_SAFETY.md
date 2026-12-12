# Phase 1.26 — bounded WaitSynchronization allocation safety

## Scope

This phase hardens the Android host-side guest synchronization bridge. It does not claim a complete Horizon synchronization implementation or change verified SVC result values.

## Findings

The Phase 1.25 registration transaction still had allocation points surrounding it: the SVC copied the decoded handle array into a heap vector; object resolution allocated another vector; notification copied the waiter list; timeout processing allocated an expired-thread list; and completion queuing could allocate only after a wait had been removed from the pending structures.

An allocation failure in those paths could escape the SVC handler or strand a blocked host-side guest thread without its pending registration.

## Changes

- Pass the decoded fixed-size ABI handle array directly from the SVC bridge.
- Resolve up to `MaxWaitHandles` into bounded stack storage and retain the resolved objects in the pending record without heap allocation.
- Reserve completion capacity for every queued completion plus every still-pending wait before accepting a new wait.
- Publish each completion before removing the pending record and reverse waiter links.
- Notify waiters in registration order without copying the waiter list.
- Process timeout expiry in place without allocating a temporary thread-ID list.
- Add regression coverage for multiple waiters awakened by one signal, FIFO completion order, completion-capacity reservation, and simultaneous timeout expiry.

## Validation boundary

The unified runtime CI must pass the host-native C++ regression suite, Android unit tests/lint, native ARM64 APK build, APK verification, and isolated ARM64 smoke APK verification. Passing this phase validates these host-side contracts only; it does not establish commercial game compatibility or equivalence to the original Horizon kernel.
