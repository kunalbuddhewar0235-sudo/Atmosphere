# Phase 0.25 — Vulkan guest-buffer reuse

## Scope

Phase 0.25 adds a device-scoped cache for host-visible Vulkan buffers populated from validated guest-allocation snapshots. The renderer's indexed-draw diagnostic now obtains its vertex and index buffers through this cache.

## Cache identity and invalidation

- Each cached resource is identified by a caller-provided nonzero allocation key and usage flags.
- The caller supplies a nonzero content revision. It must increment whenever the guest allocation bytes change.
- A matching key, usage, revision and byte size returns the existing VkBuffer/VkDeviceMemory pair without another allocation or upload.
- A changed revision or size creates a replacement. The previous resource is moved to a retired queue instead of being destroyed immediately.
- Callers mark the latest submission serial that references a resource. Retired buffers are destroyed only when collect(completedSerial) proves their last-use serial has completed.
- The cache is mutex-protected. Stable references are retained across insertions using deque-backed entries.

## Renderer diagnostic coverage

The synthetic Maxwell-derived vertex and index snapshots are each acquired twice. The second acquisition must be a cache hit before the indexed Vulkan draw is recorded. Both resources are marked used by submission serial 1; after the fence wait succeeds, collect(1) retires eligible resources and reset releases the cache before device teardown.

## Safety contract and limitations

- The renderer currently supplies fixture keys and revision 1. A production guest-allocation owner must provide stable allocation identity and advance revisions on writes/remaps.
- Submission serials are a caller-managed completion timeline, not Vulkan timeline semaphores. The caller must mark every submitted use and pass only a serial known complete (the current diagnostic uses a fence wait).
- reset() and destruction require the VkDevice to be idle and no command buffer to reference cached buffers.
- This cache avoids repeated allocations/uploads for unchanged snapshots within a live cache lifetime. It does not yet persist across renderer invocations, provide device-local staging copies, implement GPU address translation, or establish a measured frame-time improvement.
- No Switch game execution is implied; the draw still uses synthetic guest data.

## Validation

CI builds the Android ARM64 native library and APK and runs the existing host regression suite. On-device validation should confirm the offscreen indexed draw still passes and reports zero Vulkan errors.
