# Phase 0.80 — GPU Runtime Transaction and Cache Retirement Audit

## Scope

This phase validates the transaction boundary used by the supported guest GPU runtime, adds lifecycle-transition stress coverage, and audits Vulkan cache replacement/retirement rules. It does not add undocumented Tegra mapping semantics or claim that low-level metadata APIs form a cross-object transaction.

## Runtime transaction boundary

`GuestDrawRuntime` owns the address-space metadata, backing memory, validation adapter, and Maxwell command processor. Its public initialization, write, pushbuffer processing, snapshot, and reset operations are serialized by one runtime mutex.

Consequences:
- A supported runtime snapshot cannot observe a mapping transition halfway through the snapshot operation.
- A supported runtime write cannot race reset or snapshot inside the runtime.
- Reset clears the processor, address-space metadata, backing allocations, and published runtime fields while holding the same lock.
- A caller racing reset may complete before reset or receive a clean unavailable/out-of-range failure after reset; it must not observe partially reset state.
- Reinitialization after reset receives a fresh backing-allocation generation, so its exact snapshot identity differs from the prior lifetime.

The address-space object's own shared mutex separately protects its metadata for direct low-level readers and writers. That lock is not a combined transaction lock across address-space metadata and `GuestGpuMemory`; direct low-level users must still coordinate mapping mutations with backing-store operations. The supported `GuestDrawRuntime` remains the lifecycle boundary.

## Regression coverage

Extended `guest_draw_runtime_test` with a reset race:
- Concurrent guest allocation writer and snapshot reader begin together.
- Reset is invoked while those operations are active.
- Successful snapshots must contain one coherent repeated-byte pattern.
- Operations that lose the race to reset may fail cleanly; failures while the runtime still reports initialized are treated as regressions.
- Runtime must be fully uninitialized after the racing threads join and can then be initialized again.
- Existing concurrent write/snapshot coherence and generation-change-on-reinitialization checks remain.

## Vulkan cache invalidation and lease retirement audit

The cache stores immutable uploaded snapshots keyed by exact allocation identity, content revision, and Vulkan usage.

Audited behavior:
- A changed content revision creates a replacement resource rather than mutating a buffer that may still be referenced by recorded/submitted work.
- The old entry moves to the retired collection before the live entry is replaced.
- The cache retains retired resources until both conditions hold: the caller's completed submission serial reaches the entry's last-use serial, and no external lease still references the resource.
- Production draw ingestion retains a `GuestBufferLease` and marks that exact lease used; key-based use tracking remains restricted to legacy synthetic identities.
- Allocation-generation changes produce a distinct exact identity, preventing a recycled handle from hitting an earlier allocation's cached buffer.
- `collect` must only receive a completion serial that the caller has established from completed GPU work.
- `reset` refuses to clear resources while external leases remain. The caller must additionally ensure the Vulkan device is idle before reset/destruction; the cache cannot independently prove queue completion from a serial supplied by the caller.

No cache algorithm change was necessary in this audit. The required correctness contract is enforced by exact identity, immutable revision replacement, retained leases, and caller-owned submission completion.

## Remaining correctness boundaries

- Direct low-level mapping mutation and backing-store access are not a cross-object atomic transaction. Use `GuestDrawRuntime` for supported lifecycle operations.
- The Vulkan cache relies on truthful content revisions and monotonic submission/completion serials.
- Cache reset still requires device idle and no external leases.
- This phase does not implement Tegra PTEs, Horizon nvhost scheduling, a full guest synchronization ABI, or concurrent GPU execution semantics.
- CI success is not physical-device validation on the Nothing Phone 3a Adreno 810 and does not establish commercial Switch-game compatibility.

## Validation status

Pending the Phase 0.80 GitHub Actions run. A passing CI build is not device validation.
