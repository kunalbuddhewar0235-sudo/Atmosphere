# Phase 0.83 — GPU Allocation Lease Stress and Reset Safety

## Scope

This phase stress-tests the Phase 0.82 allocation read lease against concurrent allocation removal and handle reuse, and verifies that clearing the backing store waits for active readers. It focuses on the backing-store ownership boundary; it does not claim a cross-object transaction between Tegra GPU address-space metadata and backing memory.

## Existing lease mechanism reviewed

`GuestGpuMemory::AllocationReadLease` owns a shared lock on its parent `GuestGpuMemory` mutex and retains a pointer to the selected allocation. While the lease exists, exclusive operations (`unmapAllocation`, `writeAllocation`, and `clear`) cannot mutate or erase the vector element or its bytes. The lease is move-only. The shared lock must be released before the parent `GuestGpuMemory` is destroyed.

This is intentionally conservative: a read lease blocks writes to any allocation in the same backing store, not only its selected allocation. That is safe but may limit parallelism. Per-allocation locking or shared ownership can be considered only after profiling and a separate ownership design review.

## Added regression coverage

Extended `guest_gpu_memory_test` with:

1. **Concurrent reader/destructor stress**
   - Four reader threads repeatedly acquire leases and copy a 256-byte allocation.
   - A lifecycle thread repeatedly unmaps and recreates the same numeric handle with alternating full-buffer byte patterns.
   - Every successful read must contain one uniform pattern and report the same generation as its lease.
   - The test accepts only a clean `guestGpuAllocationNotFound` when a reader loses the race before acquiring a lease.
   - A startup barrier requires all readers to be ready and at least one successful read before destruction/recreation begins.
   - The test performs 500 allocation lifetimes and up to 10,000 lease acquisition attempts.

2. **Clear/reset exclusion**
   - Holds a lease while another thread calls `GuestGpuMemory::clear()`.
   - Confirms clear remains blocked while the lease can still read the original bytes.
   - Releases the lease, waits for clear to finish, and verifies the backing store is empty.

3. **Generation and reuse**
   - The existing isolated-handle test continues to verify unmap waits for a lease, the same numeric handle can be reused only after release, the new generation is distinct, and a stale expected generation is rejected.

## Lock and ownership conclusions

- A lease pins vector element and byte storage because it holds the shared lock for the entire lease lifetime.
- `unmapAllocation`, `writeAllocation`, and `clear` require the exclusive lock and therefore wait for active leases.
- `readAllocation` uses the same lease mechanism for its copy.
- The runtime-level reset/snapshot race remains serialized by `GuestDrawRuntime`'s mutex; the new clear test independently verifies the backing-store lock boundary.
- At the time of Phase 0.83, the parent `GuestGpuMemory` object had to outlive every lease. Phase 0.84 replaces that limitation with shared backing-state ownership; see `PHASE_0_84_GPU_ALLOCATION_LEASE_OWNERSHIP_AUDIT.md`.

## Boundaries not solved

- Address-space metadata and backing-store allocation lifetime are still separate objects with separate locks. The lease protects the backing allocation after it is acquired, but does not make arbitrary low-level mapping changes and backing-store operations atomic as one transaction.
- The global backing-store shared mutex serializes all writes against all leases. This is a correctness-first design and may need refinement for throughput.
- Vulkan buffer-cache leases are a distinct GPU-resource lifetime mechanism. Their existing tests cover retention until completion serial and external lease release; this phase does not replace Vulkan fence/serial retirement.
- Cache collection still depends on truthful completed submission serials; cache reset/destruction still requires device idle and no external leases.
- No Tegra PTE format, Horizon GPU scheduling, or commercial Switch-game compatibility is inferred from these tests.

## Validation status

Phase 0.83 GitHub Actions run #380 succeeded. Phase 0.84 supersedes the owner-lifetime limitation above; its own CI validation is tracked separately.
