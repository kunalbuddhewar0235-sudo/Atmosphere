# Phase 1.45 — Executor Teardown and TLS Reclamation Stress

## Scope

Audit the production executor's thread-creation rollback, per-thread TLS retirement, terminal process teardown, executor reset, and repeated resource reclamation. Keep all lifecycle operations on the existing serialized executor path.

## Defect found and corrected

`GuestProcessExecutor::addThreadWithState()` previously removed a thread's TLS address from `threadLocalRegions_` before checking whether `releaseThreadLocalRegion()` succeeded. A failed release therefore lost the only retry record. Repeated failed thread creation could leave guest TLS slots allocated until the entire process address space was destroyed.

The executor now uses `GuestThreadLocalRegionRegistry`:

- Reserve the registry node before allocating guest TLS memory, so host allocation failure cannot strand an already allocated TLR without a record.
- Track the address as soon as the address-space allocator returns it.
- Erase the record only after the address space confirms release.
- Mark failed releases pending and retry them on later thread creation, thread reaping, or terminal cleanup.
- Keep an O(1) pending count. Normal thread creation skips the registry scan entirely when there are no failed releases; the scan runs only when pending cleanup exists.
- Keep failed terminal releases indexed until a retry succeeds or the entire address space is destroyed.
- Remove the old duplicate direct-release call in the rollback lambda; a second release attempt could otherwise succeed while leaving a stale pending record.

## Regression coverage

The new native `guest_thread_local_region_registry_test` uses a fault-injecting address space to verify:

- Duplicate and invalid ownership records are rejected.
- Registry storage can be reserved before the TLS allocator commits memory.
- A failed release retains the only cleanup record.
- Retry releases only pending entries and does not touch live sibling TLRs.
- Terminal release preserves entries that fail and reclaims them after retry.
- 256 repeated transient release-failure/retry cycles return the registry and allocator to zero.
- A pending record is discarded only after full address-space destruction.

The test is added to the existing Android host-native C++ CI suite.

A second native regression, `guest_process_manager_lifecycle_test`, verifies manager-token ownership, rejects mutations through an unrelated manager, checks move-only token transfer, and runs 2,048 create/start/terminate/release cycles while asserting strictly increasing IDs and a zero process count after each cycle.

## Nothing Phone 3a impact

The registry adds no GPU work, host threads, frame-loop processing, or extra locking. Its common thread-creation path performs only an O(1) pending-count check; a full registry scan is skipped unless an earlier TLR release failed. Pending cleanup is retried only when creating or retiring guest threads. TLS ownership bookkeeping is unchanged during normal guest execution, and the existing native guest FPS and native-resolution policy remain untouched.

No performance gain is claimed without a physical-device measurement. This change is a resource-safety and repeated-lifecycle hardening step, not evidence of Switch game compatibility.

## Validation

Pending GitHub Actions for this branch. CI must pass the new fault-injection regression, the existing native suite, Android lint, and ARM64 APK build before this phase is marked verified.
