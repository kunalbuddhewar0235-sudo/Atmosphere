# Phase 0.86 — GPU Mapping Transaction and API Hardening

## Scope

Harden the boundary between `TegraGpuAddressSpace` metadata and `GuestGpuMemory` backing storage. This phase makes metadata-only registrations explicit, protects validator diagnostics under concurrent use, and introduces an owner-level lifecycle API used by `GuestDrawRuntime`. It does not invent Tegra page-table formats or claim an undocumented kernel transaction ABI.

## Findings

### Generation zero was ambiguous

`TegraGpuAddressSpace::registerMemory(handle, size)` previously defaulted its allocation generation to zero. `GuestGpuMemory::acquireAllocationReadLease` treats an expected generation of zero as a wildcard for its generic read path. Consequently, metadata created without a backing generation could be passed to the validation read path and silently match a live allocation with the same numeric handle.

The API is now explicit:

- `registerMemory(handle, size, generation)` registers a backed allocation and rejects generation zero with `backedMemoryGenerationRequired`.
- `registerMetadataMemory(handle, size)` registers metadata-only state with generation zero for range-validation fixtures and models that have no backing bytes.
- `TegraGpuBufferValidation::readResolvedMapping` rejects generation-zero mappings with `gpuMappingHasNoBackingGeneration` before acquiring a backing allocation lease.

All synthetic metadata-only tests now call the explicit API. Runtime-owned and snapshot-backed registrations use their nonzero `GuestGpuMemory` generation.

### Shared validator diagnostic was not synchronized

`TegraGpuBufferValidation` stored diagnostics in one mutable `std::string` with no synchronization. Concurrent validation or read calls on the same instance could race while clearing or writing the diagnostic.

The diagnostic is now protected by a mutex. `error()` returns a thread-safe copy rather than a reference to mutable internal storage. The diagnostic remains a shared last-published status for the validator instance, not per-operation state; concurrent operations must use their own success/failure result as the authoritative outcome.

## Owner-level lifecycle API

New `GuestGpuAllocationOwner` in `guest_gpu_allocation_owner.h/.cpp` coordinates backing allocation ownership and all VA mappings created through it.

- **Create:** allocate backing bytes, obtain the generated nonzero identity, register that exact identity in the address space, and publish owner bookkeeping. If metadata registration or bookkeeping fails, completed sub-steps are rolled back.
- **Map:** map through the address-space model, then record the VA with the owner. If mapping bookkeeping cannot be allocated, the just-created VA mapping is rolled back.
- **Retire:** unmap every VA recorded for the allocation, unregister its metadata object, and only then unmap backing storage. A retained `AllocationReadLease` naturally holds the backing store until its reader releases it.
- **Clear:** retire all allocations tracked by the owner. A final best-effort destructor cleanup is included; explicit `clear` remains the normal lifecycle path.

`GuestDrawRuntime` now creates, maps, and retires its guest allocation through this owner. Reset invokes owner retirement before clearing VA reservations and remaining memory regions. Emergency bookkeeping discard is called only after both referenced stores have been cleared.

## Regression coverage

- Backed registration rejects generation zero; metadata-only registration remains supported explicitly.
- A generation-zero mapping can still be range-validated but cannot read backing bytes through the validator.
- Concurrent calls on a shared validator exercise synchronized diagnostic publication.
- Owner create rolls back backing bytes when address-space registration fails due to a duplicate metadata handle.
- One allocation is mapped at multiple GPU VAs; an overlapping map is rejected without losing tracked mappings.
- Retirement removes every tracked VA before releasing metadata and backing bytes.
- A pinned allocation read lease blocks final backing retirement until released.
- Reusing the same numeric handle obtains a newer generation; snapshots read the replacement pattern under the new identity.
- Android native CMake and host-native CI compile/link lists include the new implementation and its dedicated lifecycle test.

## API contract and limitations

- Lifecycle mutations for an owned handle must go through `GuestGpuAllocationOwner`. Direct low-level mutation of the same handle through `GuestGpuMemory` or `TegraGpuAddressSpace` bypasses its ownership record and is outside the supported owner contract.
- The owner serializes its own create/map/retire/clear operations. The two underlying stores still have separate locks; this is not a universal cross-object lock covering arbitrary direct low-level callers.
- `forgetAfterBackingStoresCleared` is a recovery hook only. It must be called after both backing stores have already been cleared.
- Metadata-only mappings use generation zero intentionally and are not eligible for byte reads. Production-backed mappings must carry the exact nonzero allocation generation.
- Validator diagnostics are race-free, but a shared validator exposes one last-published error string; callers requiring operation-specific diagnostics should not infer them from a concurrent shared error read.
- Vulkan resource retirement still depends on truthful submission/completion serials, device-idle reset, and external lease release.
- No Tegra PTE emulation, Horizon nvhost scheduling, NVN translation, or commercial Switch-game compatibility is claimed.

## Validation

Pending Phase 0.86 GitHub Actions execution. A green CI run will establish host regression and Android build success only; it is not a physical Nothing Phone 3a validation result.
