# Phase 0.81 — GPU Mapping Replacement and Snapshot Stress

## Scope

This phase adds concurrent coverage for GPU VA mapping replacement while immutable guest-buffer snapshots are being captured. It reuses the existing exact allocation-generation checks and Vulkan cache retirement contract. No Tegra page-table or PTE behavior is inferred.

## Concurrent map/unmap/remap and snapshot test

Extended `guest_gpu_buffer_snapshot_test` with two independently allocated backing objects and one reserved GPU VA:
- Each allocation has a distinct handle, generation, and byte pattern.
- One thread repeatedly unmaps and remaps the same GPU VA to alternate backing objects.
- A second thread repeatedly requests snapshots from that GPU VA.
- A snapshot that races the intentional unmapped interval may fail with the documented unmapped/cross-mapping error.
- Every successful snapshot must report a recognized handle, that handle's exact allocation generation, and bytes matching that same allocation.
- The test verifies the final mapping remains present and that at least one snapshot completed successfully.

This exercises the existing two-stage snapshot contract: resolve one mapping, then read the exact resolved handle/offset and validate its allocation generation. Because both backing allocations remain alive for the duration of the test, a snapshot that resolved immediately before an unmap can safely finish against that resolved allocation. It must never silently read the replacement allocation through the old mapping identity.

## Stale allocation and rollback coverage

Existing tests continue to cover:
- Recycled handle with a new backing allocation generation is rejected by a stale mapping.
- Re-registering the new generation and remapping allows snapshots with a distinct identity.
- Invalid or out-of-reservation mappings are rejected without creating a mapping.
- Overlapping mappings, freeing mapped reservations, and unregistering mapped objects are rejected.
- Runtime initialization performs rollback on backing allocation, metadata registration, mapping, and host allocation failures.

The test suite does not currently inject deterministic allocator failures into STL containers. Therefore, exception-safety under arbitrary host allocation failure is not claimed as newly stress-tested by this phase.

## Vulkan cache audit

The Phase 0.80 audit remains applicable:
- Cache identity includes handle, allocation generation, allocation offset, and range size.
- Content revision changes replace immutable buffers.
- Retired buffers remain alive until both completion serial and external lease conditions are satisfied.
- Collection/reset correctness depends on truthful caller-provided GPU completion and device-idle guarantees.

Existing cache lease, capacity, concurrency, draw-integration, and Vulkan device tests remain part of the CI regression suite; this phase does not weaken or bypass those tests.

## Concurrency boundary and limitations

- Address-space metadata operations are protected by the address-space shared mutex.
- A snapshot reads the exact resolved mapping; it does not perform a second GPU-VA resolution after mapping replacement.
- The direct low-level API does not make address-space metadata mutation and backing-allocation destruction one cross-object transaction. Callers must keep a resolved backing allocation alive until an in-progress read using that resolution has finished. The stress test deliberately keeps both backing allocations alive.
- The supported `GuestDrawRuntime` serializes its public lifecycle, write, and snapshot operations with its runtime mutex.
- This does not implement Tegra PTEs, Horizon nvhost scheduling, GPU page-fault handling, or a full guest synchronization ABI.
- CI success is not physical-device validation on the Nothing Phone 3a Adreno 810 and does not establish commercial Switch-game compatibility.

## Validation status

Pending the Phase 0.81 GitHub Actions run.
