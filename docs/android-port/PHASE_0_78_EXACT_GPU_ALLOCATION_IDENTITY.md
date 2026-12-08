# Phase 0.78 — Exact Guest GPU Allocation Identity

## Scope

Replace the finite 64-bit snapshot hash as the production Vulkan guest-buffer cache identity. This phase covers identity construction, exact cache matching, and regression coverage. It does not implement Tegra page tables or make low-level address-space metadata thread-safe.

## Finding and correction

### P0.78-GPU-01 — A finite hash was treated as allocation identity

The previous snapshot path calculated a 64-bit FNV-1a value from memory handle, allocation generation, allocation offset, and range size. Although useful as a compact fingerprint, a finite hash can collide and therefore cannot prove that two ranges are the same allocation.

Correction:
- Added `GuestGpuAllocationIdentity`, containing the exact tuple `(memoryHandle, allocationGeneration, allocationOffset, size)`.
- Equality compares every tuple field directly; no hash is involved.
- Snapshots now publish this exact identity instead of a `cacheKey`.
- Both production cache acquisition overloads accept and compare the exact identity.
- Guest draw ingestion passes `snapshot.identity` into `acquireLease`.
- Cache entries retain the exact identity through replacement and retirement.

### P0.78-GPU-02 — Preserve synthetic probe compatibility without weakening production identity

Some standalone cache probes use synthetic integer keys and do not represent a guest allocation. Compatibility overloads remain for those probes and place their keys in an explicitly separate legacy identity namespace. Production guest draw ingestion does not call those overloads. Key-based `markUsed` is likewise limited to legacy entries; production submission lifetime tracking continues to use exact retained leases.

## Regression coverage

- Snapshot tests verify all four identity fields, stable identity for the same range, and changed identity for a different range or a recycled allocation generation.
- Cache tests create distinct identities differing independently by handle, generation, offset, and size. Each must allocate a distinct Vulkan buffer; reacquiring the exact same identity and revision must hit the same buffer.
- Invalid zero/uninitialized identities are rejected.
- Existing lease, replacement, retirement, submission serial, capacity, and reset tests remain in place.

## Remaining correctness boundaries

- `TegraGpuAddressSpace` remains metadata-only and is not internally synchronized. The supported `GuestDrawRuntime` path serializes its mapping and snapshot operations; direct low-level callers must externally serialize mutations against resolve/read.
- The cache still relies on the caller to increment content revision whenever bytes change within the same allocation identity.
- The raw-pointer cache API and legacy integer-key APIs remain for existing synthetic tests/probes. Production guest draw ingestion uses `GuestBufferLease` with the exact tuple.
- Cache collection still requires truthful monotonic submission serials and completed GPU work. Reset still requires device idle and no external leases.
- This work does not establish actual Nothing Phone 3a rendering or commercial Switch-game compatibility.

## Validation status

The implementation is committed. CI must pass the native regression suite, Android tests/lint, and ARM64 APK builds before this phase is considered CI-verified. A passing CI build is not device validation.
