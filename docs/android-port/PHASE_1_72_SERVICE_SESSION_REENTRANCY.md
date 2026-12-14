# Phase 1.72 — synchronous service-session reentrancy guard

## Finding

GuestServiceSession serializes synchronous dispatch with a non-recursive mutex. A same-thread endpoint callback that re-entered sendSyncRequest on the same session would block while attempting to acquire the mutex already held by that thread.

## Correction

- Added a thread-local dispatch-context chain for the current call stack.
- A recursive request on the same session now returns SessionBusy before attempting to lock the dispatch mutex.
- Nested requests on different sessions remain permitted.
- Cross-thread requests on one session continue to serialize through the existing mutex.
- Dispatch context is restored after both successful endpoint returns and caught endpoint exceptions.

## Regression coverage

A reentrant endpoint calls sendSyncRequest on its own session from inside dispatch. The nested call must return SessionBusy immediately while the outer request completes and publishes its reply. Existing concurrent-caller tests continue to check that a single endpoint never has two active synchronous dispatches on the same session.

## Scope

This remains a transport-neutral opaque request/reply session layer. It does not implement HIPC/TIPC descriptors, domain objects, service command IDs, or service-specific behavior.

## Device impact

The guard uses a small stack context and thread-local pointer chain. It introduces no heap allocation, guest-memory copy, busy-spin, or CPU-affinity change. Different service sessions are not globally serialized.
