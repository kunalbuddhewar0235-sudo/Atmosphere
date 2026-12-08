# Phase 0.77 — Resolved GPU Mapping Snapshot Consistency

## Scope

This phase tightens the boundary between GPU virtual-address metadata and handle-backed guest GPU storage. It does not implement Tegra page tables, physical GPU mappings, or a concurrent nvhost address-space ABI.

## Finding and correction

### P0.77-GPU-01 — Snapshot resolved the same GPU VA twice

Previously, `snapshotMappedGuestBuffer` resolved a GPU VA to obtain the allocation handle and offset, then called `TegraGpuBufferValidation::readMapped`, which resolved the VA again before reading the backing allocation. If the metadata mapping changed between those two resolutions, the snapshot could identify one mapping while reading bytes from another.

Correction:
- Added `readResolvedMapping` to `TegraGpuBufferValidation`.
- Snapshot now resolves the requested range once and reads using that exact `ResolvedMapping` value.
- The backing allocation read remains protected by `GuestGpuMemory`'s shared mutex and returns the allocation generation and content revision from the same read operation.
- The read helper rejects a null destination, empty request, or request larger than the resolved mapping's contiguous extent.
- Existing `readMapped` now resolves once and delegates to the same helper, keeping one implementation of the backing-read checks.

Regression coverage:
- Existing snapshot tests continue to verify handle, allocation offset, generation, content revision, immutable copied bytes, range identity, handle reuse, and unmapped/cross-mapping failures.
- The snapshot test now exercises the revised single-resolution path through the public snapshot API.

## Concurrency contract and remaining boundary

This change removes the duplicate metadata lookup; it does **not** make `TegraGpuAddressSpace` thread-safe. Its vectors still have no internal mutex. Nor does it create one lock spanning address-space metadata and backing allocation storage.

The supported runtime path remains serialized by `GuestDrawRuntime`'s lifecycle mutex across mapping changes, allocation writes, pushbuffer processing, and snapshots. Callers using `TegraGpuAddressSpace` and `GuestGpuMemory` directly must externally serialize mapping mutations against resolve-plus-read operations.

The backing allocation read is coherent with respect to writes and unmaps performed through `GuestGpuMemory`; it cannot by itself prove that a concurrently mutated address-space mapping remained installed. A future unified GPU allocation/address-space object or explicit shared transaction lock is required before permitting concurrent low-level map/unmap and snapshot operations.

## Cache identity and Vulkan lifetime notes

- Snapshot cache identity is currently a 64-bit FNV-1a hash of handle, allocation generation, allocation offset, and snapshot size. It is deterministic and distinguishes ordinary allocation lifetimes/ranges, but a finite hash is not a mathematically collision-free identity. A future cache API should accept and compare the full identity tuple rather than treating the hash as unique proof.
- Prefer `GuestBufferLease` and `markUsed(lease, serial)` for submission lifetime tracking. The key-based legacy `markUsed` API can update matching live and retired entries and is less precise when identities are reused.
- Cache collection still depends on truthful monotonically ordered submission serials and the caller passing a completed serial only after the corresponding GPU work is complete.
- Cache reset remains a device-idle / no-external-leases operation.

## Validation status

CI must pass for the implementation and regression suite. A passing CI build is not evidence of actual Nothing Phone 3a Adreno 810 rendering or commercial Switch-game compatibility.
