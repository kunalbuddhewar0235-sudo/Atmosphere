# Phase 1.44 — Process/Thread Ownership and Teardown Recovery

## Scope

Audit process/thread ownership indexes, rollback after partial registration, owner reclamation when the guest handle table is full, and sync-object identity across runtime reset.

## Defect found and corrected

`GuestProcessSyncRuntime::reset()` cleared the object table and wait indexes but reset `nextObjectId_` to 1. A `shared_ptr<GuestSyncObject>` obtained from the public low-level handle-table accessor can outlive reset. Because pending waiters are indexed by `objectId()`, reusing the same ID in a later session could let notification of a new event complete a wait registered against that retained old object.

The fix treats object IDs as runtime-lifetime tokens, just like completion sequence IDs and process IDs. Reset still removes all active handles, wait links, pending waits and completions, but it no longer rewinds the object-ID allocator. The zero exhausted sentinel remains exhausted across reset; a reset cannot revive an exhausted ID namespace.

## Ownership rollback and recovery coverage

- Added a one-shot native-test failure point after the process-to-thread ownership set has accepted a child but before the reverse thread-to-process index is published.
- Verified the failed registration removes the partial ownership edge, the thread handle, the thread lookup and the live-thread record; the same guest TID can then be registered successfully.
- Filled all 1,024 guest handle slots and forced process-handle publication to fail. Verified the process owner map is rolled back and the handle table remains unchanged.
- Freed one handle slot, retried process creation, then closed and terminated the new record and all remaining handles to verify clean reclamation.
- Added a reset regression that retains an old event object across reset, reinserts it through the low-level test API, and verifies signaling a new-session event does not complete the old object's wait.
- Added a cross-runtime regression where separate runtimes intentionally produce equal numeric object IDs; signaling one runtime's event must not complete a wait on the other runtime's object.
- Extended the object-ID exhaustion test to verify reset does not return the allocator to generation 1.

## Device impact

The production change adds no GPU work, JIT work, host threads, or per-frame allocations. It prevents identity aliasing without adding locks or increasing the fixed handle-table size. No frame-rate override or render-resolution policy is introduced; native guest FPS and the existing native-resolution contract remain unchanged.

No Nothing Phone 3a performance improvement is claimed from this bookkeeping fix. Android ARM64 build validation is separate from physical-device stability and performance testing.

## Validation

Pending GitHub Actions workflow for this branch. The native regression suite must pass before this phase is marked CI-verified.
