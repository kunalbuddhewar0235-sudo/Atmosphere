# Phase 0.82 — Pinned Guest GPU Allocation Reads

## Scope

This phase adds an explicit backing-allocation read lease so a resolved GPU mapping cannot race backing-store unmap, clear, write, or same-handle reuse while its snapshot bytes are being copied. It preserves the metadata-only Tegra address-space model and does not infer PTE behavior.

## Implementation

Added `GuestGpuMemory::AllocationReadLease`:
- Acquired by allocation handle and optional expected generation.
- Holds a shared lock on the backing store for its lifetime.
- Exposes the pinned handle, generation, content revision, and a bounded read operation.
- Rejects a stale expected generation at acquisition.
- Prevents `unmapAllocation`, `clear`, and writes from acquiring the backing store's exclusive lock until the lease is released.
- `readAllocation` now uses the same lease path, keeping legacy reads protected for the duration of the copy.

`TegraGpuBufferValidation::readResolvedMapping` now acquires a lease using the generation captured by address-space resolution, then reads through that pinned lease. Thus a snapshot cannot resolve an old mapping, lose its allocation to unmap/reuse, and accidentally read bytes from a new allocation with the same numeric handle.

## Regression coverage

Extended `guest_gpu_memory_test`:
- Acquires a generation-qualified lease and verifies its identity and bytes.
- Starts an asynchronous unmap while the lease is held and confirms it remains blocked.
- Releases the lease and confirms unmap completes.
- Reuses the same numeric handle and confirms the new generation differs.
- Confirms acquiring a lease with the stale generation fails with `guestGpuAllocationGenerationMismatch`.

Existing snapshot tests continue to cover stale mappings, mapping replacement, and exact allocation identity. Existing Vulkan cache lease/device tests continue to cover immutable GPU buffer retention through submitted work and collection after fence completion and lease release.

## Locking and ownership contract

The current implementation deliberately uses the backing store's shared mutex as the pin. This is conservative: an active read lease also blocks writes and other exclusive backing-store operations for its lifetime. Snapshot leases are short-lived and released when the copy completes. This favors correctness over parallel backing-store write throughput; per-allocation locks can be considered later if profiling demonstrates a need.

A lease must not outlive its owning `GuestGpuMemory` object. The owner must stop new operations and ensure all leases are released before destroying the memory object. The supported `GuestDrawRuntime` already serializes reset and snapshot operations; direct low-level callers must obey the same object-lifetime rule.

The address-space metadata lock and backing-store lock remain separate. The pin guarantees the resolved backing allocation remains present and unchanged during the read; it does not make arbitrary low-level address-space mutation plus backing-store mutation a single transaction.

## Remaining boundaries

- This does not implement Tegra PTEs, Horizon nvhost scheduling, GPU page-fault handling, or a full guest synchronization ABI.
- Vulkan cache collection still requires truthful caller-provided completion serials; cache reset/destruction still requires device idle and no external leases.
- No deterministic STL allocator-failure injection was added; exception rollback remains covered only where existing code and tests exercise it.
- CI success is not physical-device validation on the Nothing Phone 3a Adreno 810 and does not establish commercial Switch-game compatibility.

## Validation status

Pending the Phase 0.82 GitHub Actions run.
