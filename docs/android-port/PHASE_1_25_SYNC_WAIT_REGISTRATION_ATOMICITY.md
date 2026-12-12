# Phase 1.25 — atomic synchronization wait registration

## Bug found

`GuestProcessSyncRuntime::waitSynchronization()` published a pending wait and then appended its thread ID to each waited object's reverse waiter list. Both the map insertion and vector growth can allocate. If allocation failed partway through this sequence, the pending wait and some reverse links could remain published even though the SVC boundary did not receive a successful blocked result. This could strand the thread in a partial wait registration and retain stale waiter IDs.

## Correction

- Treat the pending wait and all object-to-thread backlinks as one transaction.
- Catch allocation failures from pending-map insertion, waiter-map creation, and waiter-vector growth.
- Remove every backlink already inserted, erase the pending wait, and return the explicit `OutOfResource` result.
- Map the resource-failure disposition to the guest SVC's `OutOfResource` result instead of reporting an invalid state.
- Keep the failure injection and waiter-link inspection hooks narrowly named for native regression tests.

## Regression

`guest_process_sync_runtime_test.cpp` injects failure after the first of two waiter links. It verifies the pending wait and both backlinks are rolled back, no completion is queued, the same thread can submit a subsequent wait, and the subsequent wait completes normally with one completion and no remaining links.

## Scope

This hardens the Android host runtime's synchronization registration transaction. It does not claim full Horizon synchronization-object or kernel scheduling compatibility.
