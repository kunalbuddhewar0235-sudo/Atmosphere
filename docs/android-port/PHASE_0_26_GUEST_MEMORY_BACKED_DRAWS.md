# Phase 0.26 — guest-memory-backed draw snapshots

## Scope

Phase 0.26 adds a reusable CPU snapshot boundary between the existing guest GPU VA metadata model and the Vulkan guest-buffer cache. A requested GPU VA range must resolve wholly inside one current mapping, resolve to a registered allocation handle/offset, and be readable from the matching handle-backed guest allocation before any bytes are passed to Vulkan buffer upload.

The offscreen indexed-draw diagnostic now obtains its vertex and index byte ranges through this snapshot API instead of reading directly into untyped local byte vectors.

## Snapshot identity

- Snapshot cache identity is a deterministic nonzero 64-bit hash of allocation handle, allocation offset, and range size.
- Content revision remains caller-owned and must change whenever bytes in that range are modified or the allocation is remapped/reused.
- The snapshot stores the resolved handle, allocation offset, original guest VA, and a bounded byte vector.
- Each snapshot read resolves the current GPU VA mapping again; unmapped ranges and cross-mapping ranges are rejected.
- The current fixture uses revision 1 because its backing allocation is immutable for the duration of the diagnostic. A production allocation owner must provide real revisions.

## Safety and limits

- This is a metadata-level address-space model and a handle-backed CPU snapshot, not hardware Tegra GMMU/page-table translation.
- Snapshot creation copies the requested bytes into a bounded host vector. A later optimization may use pinned/staging or direct mapped host-visible memory only after lifetime, coherency, and device-local upload behavior are implemented and measured.
- The snapshot API does not parse live game memory, discover guest allocations, or ingest actual Horizon/NVDRV command streams.
- The Vulkan cache still requires the owner to mark all submissions and collect only completed serials. The current diagnostic waits on its fence before collection/reset.
- The existing 0.25 offscreen rendering and synthetic fixture remain the regression baseline.

## Validation

The new native test covers valid mapped reads, stable identity for the same allocation range, distinct identity for another range, cross-mapping rejection, empty-range rejection, and missing allocation backing. CI also rebuilds the ARM64 Android APK.
