# Phase 0.79 — GPU Allocation Lifetime and Address-Space Synchronization

## Scope

This phase strengthens the metadata-level GPU address-space model and the supported guest draw runtime. It binds a mapping to the lifetime of its backing allocation, serializes concurrent address-space operations, and makes runtime initialization roll back on host allocation failure.

This is not a Tegra page-table implementation. It does not infer PTE formats, physical page tables, compression metadata, or undocumented Switch mapping semantics.

## Findings and corrections

### P0.79-GPU-01 — A GPU mapping identified a backing object only by reusable handle

A mapping retained a memory handle but not the generation of the handle-backed allocation. After unmapping and recreating an allocation with the same handle, an old GPU mapping could resolve to the new allocation.

Correction:
- Memory registration now optionally records the backing allocation generation.
- Mapping creation copies that generation into the mapping record.
- Resolve returns the generation together with handle, offset, and contiguous range.
- Resolved reads reject a backing allocation whose current generation differs from the mapping's captured generation.
- The production runtime creates the backing allocation first and registers the exact returned generation before publishing the mapping.
- A regression proves a stale mapping fails after handle reuse and succeeds only after explicit metadata unmap/re-register/remap.

Generation zero remains an explicit compatibility mode for low-level synthetic metadata tests. The supported runtime path always supplies a nonzero generation.

### P0.79-GPU-02 — Address-space metadata had no internal synchronization

Concurrent resolve and mapping mutation could race over vectors and invalidate iterators or references.

Correction:
- Mutations and clear use an exclusive shared-mutex lock.
- Resolve and metadata counts use shared locks.
- Error text is returned by value under a shared lock rather than exposing an unprotected reference.
- A concurrent resolve/remap stress regression exercises the public metadata API.

The lock protects the address-space object's own metadata only. It does not create a cross-object transaction spanning address-space metadata and backing-store bytes. The generation check makes stale handle reuse fail closed; callers that need a fully atomic map/unmap-plus-read transaction must still serialize those operations at their owning runtime boundary.

### P0.79-GPU-03 — Runtime initialization could leak partial state on host allocation failure

Initialization performed multiple vector-backed metadata and backing-store allocations. A `std::bad_alloc` from an address-space vector operation could escape before cleanup.

Correction:
- Backing allocation creation, metadata registration, VA reservation, and mapping publication now run inside one guarded initialization block.
- The backing allocation is created before metadata registration so its generation is available.
- Any failed operation or `std::bad_alloc` resets processor, address-space metadata, and backing memory before returning a stable error.

## Regression coverage

- Address-space resolve returns the registered allocation generation.
- Concurrent resolve and unmap/remap stress validates coherent metadata observations.
- Snapshot tests verify stale mappings reject a recycled allocation handle.
- Explicit remapping with the replacement generation succeeds and produces a distinct exact allocation identity.
- Existing range, bounds, cache identity, and immutable snapshot tests remain in place.

## Remaining correctness boundaries

- The address-space mutex does not by itself synchronize a transaction across address-space metadata and `GuestGpuMemory`. Use the serialized `GuestDrawRuntime` path for supported runtime operations; direct low-level callers must coordinate backing-store lifetime and mapping mutation.
- Generation-zero registrations are retained only for legacy synthetic callers; production runtime registration is generation-bound.
- The Vulkan buffer cache still depends on accurate content revisions and truthful monotonic submission/completion serials. Reset still requires device idle and no external leases.
- Low-level cache reset/lease retirement policy is unchanged.
- This remains a metadata model, not Tegra PTE emulation or Horizon nvhost scheduling.
- CI success does not establish behavior on the Nothing Phone 3a Adreno 810, nor commercial Switch-game compatibility.

## Validation status

Pending the Phase 0.79 GitHub Actions run. A passing CI build is not device validation.
