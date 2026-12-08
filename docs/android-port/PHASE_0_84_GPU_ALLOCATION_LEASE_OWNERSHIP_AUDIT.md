# Phase 0.84 — GPU Allocation Lease Ownership Audit

## Scope

Audit the `GuestGpuMemory` allocation read-lease ownership boundary, correct lifetime hazards, and add regressions for lease survival and move assignment across distinct backing stores.

## Finding: lease did not own its parent state

Before this phase, `AllocationReadLease` held a `std::shared_lock` referring to the mutex inside its parent `GuestGpuMemory` and a raw pointer to an allocation in the parent's vector. The lock protected the allocation while the parent existed, but did not extend the parent's lifetime. Destroying the wrapper while a lease remained active could leave the lease with a dangling mutex and allocation pointer. The old documentation correctly identified this as a caller lifetime precondition, but the API did not enforce it.

## Correction

Moved the mutable backing store into a heap-allocated shared `State` containing:
- the shared mutex,
- mapped guest regions,
- handle-backed allocations,
- the next allocation generation, and
- the memory budget.

`GuestGpuMemory` owns a `std::shared_ptr<State>`. Every successful allocation read lease also owns that same state. The lease therefore keeps both the mutex and allocation storage alive until it releases its lock and state reference. The wrapper itself remains non-copyable and non-movable, preserving its previous effective ownership semantics.

### Move safety

The lease has explicit move construction and move assignment. Its member order is deliberate: the lock is destroyed before the shared state reference. Move assignment explicitly unlocks the destination lease before releasing its previous state reference, then adopts the source state before adopting the source lock. This prevents destroying a mutex while a `shared_lock` still refers to it.

## Regression tests added

1. **Lease survives wrapper destruction**
   - Create an allocation and acquire a lease from a dynamically owned `GuestGpuMemory`.
   - Destroy the wrapper.
   - Read the original bytes and verify the generation through the surviving lease.
   - Release the lease and verify it becomes invalid.

2. **Move assignment across owners**
   - Acquire destination and source leases from two distinct backing states.
   - Move-assign source into destination.
   - Destroy both wrappers.
   - Verify destination lease still reads the source allocation's bytes.
   - Release the destination lease.

3. **Existing concurrency coverage retained**
   - Concurrent reader/allocation-recreation stress.
   - `clear()` exclusion while a lease is active.
   - Generation mismatch after handle reuse.
   - Unmap waits until active lease release.

## Additional audit notes

- The `State` is retained only while a wrapper or lease owns it; no permanent global allocation lifetime is introduced.
- A surviving lease is read-only. After the wrapper is destroyed, no public API remains to mutate or clear that state; the state is reclaimed after the last lease releases it.
- A lease still serializes all writes and exclusive operations in the same backing state. This global shared mutex is conservative and may constrain parallel throughput.
- The lease only protects backing allocation state. It does not make arbitrary Tegra address-space metadata updates and backing-store changes one atomic transaction.
- Vulkan cache retirement remains separate and still requires truthful completed submission serials, device-idle reset/destruction, and no outstanding external resource leases.
- No Tegra page-table semantics, Horizon GPU scheduling behavior, or commercial Switch-game compatibility is inferred.

## Validation

Pending the Phase 0.84 GitHub Actions run. CI validates the host regression suite and Android build contracts; it does not establish physical Nothing Phone 3a execution.
