# Phase 0.85 — GPU Mapping and Backing Allocation Identity Audit

## Scope

Audit the boundary between `TegraGpuAddressSpace` metadata and `GuestGpuMemory` backing allocations. The objective is to reject stale handle reuse, make failed lookups fail closed, and exercise mapping retirement/recreation concurrently with snapshot readers. No Tegra page-table format or undocumented Horizon transaction semantics are assumed.

## Findings and correction

### Failed resolve retained stale output

`TegraGpuAddressSpace::resolve` previously returned `false` without clearing its output argument. A caller reusing a `ResolvedMapping` could accidentally inspect a prior successful mapping after a failed lookup. The function now resets the result before attempting resolution.

Regression coverage seeds every result field with nonzero sentinel values, performs a failed resolve, and verifies that handle, offset, contiguous size, and allocation generation are all zero.

## Cross-object lifetime and generation contract

The current metadata and backing store remain independently synchronized:

- `TegraGpuAddressSpace` serializes its own reservation, registration, mapping, unmapping, and resolve operations.
- `GuestGpuMemory` serializes allocation reads, writes, unmap, and clear. A read lease pins the selected allocation generation.
- `ResolvedMapping::allocationGeneration` is copied into the mapping when it is created.
- `readResolvedMapping` acquires a generation-qualified backing allocation lease. If a numeric handle was recycled, an old mapping cannot silently read the new allocation.
- A successful snapshot uses one resolved mapping and then reads that exact handle/offset/generation; it does not resolve the VA a second time.

This permits a snapshot to linearize at its metadata resolve and read a consistent allocation generation, or fail cleanly if that generation has already been retired. The metadata and backing operations are not one cross-object atomic transaction; generation validation is the guard at the boundary.

## Added concurrent lifecycle regression

A new snapshot test repeatedly:
1. Unmaps the GPU VA mapping.
2. Unregisters its metadata memory object.
3. Unmaps the backing allocation.
4. Recreates the same numeric handle with a new generation and a distinct full-buffer byte pattern.
5. Registers the new generation and maps it at the same GPU VA.

A concurrent snapshot reader may observe a complete old-generation snapshot, a complete new-generation snapshot, or an expected clean failure during the unmapped/retirement window. It must never report bytes from one generation under another generation's mapping identity.

The test checks all 64 returned bytes, allocation generation, allowed failure classes, and final mapping state.

## Existing constraints and limitations

- `registerMemory` still permits generation zero for metadata-only/legacy tests that do not bind to a backing `GuestGpuMemory` object. Production `GuestDrawRuntime` registers the nonzero generation returned by `mapAllocation`. A low-level caller that chooses generation zero while also reading a live backing store intentionally opts out of stale-generation protection; production paths must not do this.
- Callers performing low-level multi-object changes must follow the safe retirement order exercised here: remove GPU mapping, unregister metadata object, then unmap backing storage; recreate backing storage, register its exact generation, then publish the mapping.
- This is an API-level sequencing contract, not a single lock shared across both objects. A future unified owner/transaction abstraction could enforce the sequence for additional low-level callers.
- `TegraGpuBufferValidation::error()` exposes mutable per-instance diagnostic state and is not designed for concurrent calls on the same validation object. Current supported `GuestDrawRuntime` calls are serialized by its mutex; standalone callers should use one validation instance per concurrent operation or externally synchronize it.
- Vulkan cache retirement remains a separate GPU execution lifetime contract: completed serials must be truthful, and reset/destruction still requires device idle and no external resource leases.
- No Tegra PTE format, Horizon GPU scheduler, or commercial Switch-game compatibility is inferred.

## Validation

Pending Phase 0.85 GitHub Actions validation. CI covers host regressions and Android build contracts, not physical Nothing Phone 3a execution.
