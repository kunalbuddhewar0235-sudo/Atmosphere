# Phase 0.91B — Guest GPU allocation transaction boundary

## Objective

Serialize allocation-owner writes, GPU-VA snapshots and allocation retirement through one owner-level transaction boundary. Preserve exact allocation-generation identity across mapping resolution and backing-store reads.

## Implementation

`GuestGpuAllocationOwner` now exposes:

- `writeAllocation`: serializes a guest allocation write under the allocation-owner mutex and verifies the backing report still carries the owner's allocation generation.
- `snapshotMappedBuffer`: holds the same owner mutex while resolving the GPU VA, checking the owner record and acquiring a generation-qualified backing read lease. It copies the requested byte range and publishes an immutable snapshot with exact allocation identity and content revision.

`GuestDrawRuntime` routes its public write and snapshot operations through those owner methods. The runtime mutex continues to serialize initialization, pushbuffer processing, writes, snapshots and reset within one runtime session.

## Regression coverage

The allocation-owner test verifies:

- original snapshots remain immutable after a later write;
- the next snapshot observes a higher content revision;
- allocation generation remains the same for content updates;
- handle reuse receives a newer generation;
- replacement snapshots contain replacement bytes;
- metadata-only mappings with generation zero cannot be snapshotted as backed guest allocations;
- retirement waits for pinned backing read leases.

The existing runtime test continues to exercise concurrent writes/snapshots and reset/recreate lifecycle behavior.

## Contract and limitations

The supported runtime mutation path is through `GuestGpuAllocationOwner` and `GuestDrawRuntime`. Direct low-level mutation through `TegraGpuAddressSpace` or `GuestGpuMemory` bypasses the owner transaction and remains unsupported concurrently with owner operations.

This is a host-side metadata/backing-store transaction. It does not implement Tegra hardware page tables, PTE semantics, physical-page mappings, GPU MMU translation or an nvhost kernel ABI.

## Validation

- `guest_gpu_allocation_owner_test` passes with warnings treated as errors.
- `guest_draw_runtime_test` passes.
- Full host-native regression suite passes.
- Android ARM64 native library and APK build pass.
- Device-side Phase 0.90 synthetic draw regression remains green.

A passing CI run does not establish live Switch game graphics.
