# Phase 0.81 — Guest GPU Allocation Content Revisions

## Problem found during integration audit

An allocation lifetime generation distinguishes a newly created backing allocation from an older allocation that used the same numeric handle. That is necessary for avoiding stale cache reuse after handle recycling, but it does not distinguish two different byte contents written during the same allocation lifetime.

The Vulkan guest-buffer cache accepts a separate monotonically increasing content revision. Before this phase, the guest allocation snapshot exposed the allocation generation but not the content revision, leaving the integration boundary without a first-class revision value to pass to that cache.

## Implemented contract

- Each handle-backed allocation starts at content revision 1.
- Each successful `writeAllocation` increments the content revision.
- Failed writes do not change bytes or revision.
- Reads report both allocation generation and current content revision while holding the allocation read lock.
- `TegraGpuBufferValidation::readMapped` can return both values.
- `GuestGpuBufferSnapshot` now carries `allocationGeneration` and `contentRevision` separately.
- The stable snapshot `cacheKey` remains based on allocation identity and byte range. Consumers must use `contentRevision` as the Vulkan cache's revision argument so a write refreshes the immutable uploaded buffer.

## Regression coverage

- Allocation content revision is nonzero on creation.
- A successful write preserves allocation generation and increments content revision.
- A snapshot after a write contains the new bytes and new content revision.
- The snapshot cache key remains stable for the same allocation and byte range across writes; revision is the invalidation signal.
- The old immutable CPU snapshot retains its original bytes.

## Scope and limitations

This is a software backing-store revision contract. It does not establish Tegra hardware cache-coherency semantics, GPU cache flush behavior, DMA visibility, or CPU/GPU synchronization primitives. Those require separate Switch evidence and hardware-facing validation.
