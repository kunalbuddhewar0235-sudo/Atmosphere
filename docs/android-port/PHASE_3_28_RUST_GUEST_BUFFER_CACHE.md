# Phase 3.28 — Rust-backed guest-buffer cache lifecycle

## Scope

Phase 3.28 moves the live guest-buffer backing allocation and GPU submission pin lifecycle into Rust while retaining the existing C++ renderer as the owner of the Vulkan device, command buffers, queue submission, fences, and guest-cache identity/revision policy.

This is an incremental ownership migration, not a replacement renderer. The C++ cache remains responsible for lookup keys, immutable revision selection, LRU decisions, and shared_ptr leases. Rust now owns the actual VkBuffer/VkDeviceMemory allocation for cache entries created through the Vulkan-instance-aware constructor.

## Implemented

- Production VulkanDeviceResourceManager now passes its existing VkInstance, VkPhysicalDevice, and VkDevice into GuestBufferCache. No second Vulkan device or queue is created.
- GuestBufferCache uses the Phase 3.27 Rust Ash memory backend when the shared-device context is available. The old constructor remains as a C++ fallback for synthetic/host tests and for devices where Rust context initialization fails.
- Rust allocates each guest VkBuffer/VkDeviceMemory backing, persistently maps it, copies the immutable snapshot and flushes non-coherent ranges. C++ stores the generation-qualified token and native VkBuffer handle; memory is null on the C++ object because Rust keeps the allocation mapped.
- Rust release is used for cache eviction, retired-revision collection, and reset. C++ leases still retain immutable buffer revisions until the renderer's exact fence watermark permits retirement.
- Each submitted draw batch sends its unique Rust resource IDs to Rust in one prepare/commit call. C++ serials are mapped to a separate contiguous Rust serial sequence so unrelated renderer serial gaps cannot stall Rust fence retirement.
- The Rust submission is committed only after the queue accepts the work. The C++ renderer still owns the actual vkQueueSubmit call and completion fence. Failed queue submissions cancel a prepared Rust reservation.
- Cache collection completes Rust submissions only when the C++ renderer reports the corresponding contiguous completed fence watermark. Out-of-order completion cannot free a Rust backing prematurely.
- Rust readback verifies the generation, VkBuffer handle and actual allocation size, waits for GPU-write completion, invalidates mapped cache lines, and copies CPU-visible bytes.
- Failed Rust release tokens are retained in an orphan list with their C++ accounting pin. Later collection retries them; failed rollback no longer silently untracks the backing.
- Device-idle reset completes Rust pins, releases cached allocations, destroys the Rust context, and resets both serial epochs. A subsequent allocation reinitializes the Rust context against the same Vulkan device and starts its serial sequence at 1.
- If a lease outlives cache teardown, the cache waits for device idle and retires the Rust backing before VkDevice destruction. If the device is already lost, a separate no-dispatch abandonment path leaves final native reclamation to vkDestroyDevice.
- The Android cache device probe now uses the Rust-backed constructor, verifies the Rust CPU readback, submits a GPU write to the old revision, verifies the retired buffer remains until its fence, verifies release after completion, resets the context, and checks allocation/readback after context reinitialization.
- Android build identity is version code 116 / 0.76.39-phase-3.28-rust-guest-buffer-cache.

## Synchronization contract

The renderer remains the single authority for queue submission and VkFence completion. The Rust cache receives only resource IDs and host-side serial notifications; it never fabricates a fence or reports work completed by itself.

The sequence for a live draw batch is:
1. C++ decodes and records Maxwell draws, retaining the immutable GuestBufferLease objects.
2. After vkQueueSubmit succeeds, C++ passes unique Rust resource IDs to prepare/commit.
3. The renderer retains the draw report/leases until its fence completes.
4. C++ advances its contiguous completed submission watermark and calls GuestBufferCache::collect.
5. The cache retires the corresponding Rust serials; only then can release destroy the backing VkBuffer/VkDeviceMemory.

If the Rust bookkeeping bridge fails, C++ leases still retain the native resource until the renderer fence completes. The bridge failure is counted and exposed in the Vulkan surface diagnostic; the system fails closed rather than releasing early.

## Explicitly not completed

- Guest-buffer identity/revision lookup, LRU policy, cache entry containers, and shared_ptr lease records remain C++.
- Images, textures, render targets, samplers, descriptor bundles, and pipeline cache ownership are not migrated by this phase.
- This phase does not implement Tegra PTE/page-table semantics, tile/compression layouts, Maxwell shader translation, NVN rendering, or a complete game GPU pipeline.
- It does not prove NSP/XCI title-session rendering or playable-game execution.
- The Android device probe is built into the APK but still must be run on the Nothing Phone 3a. CI verifies host Rust tests, ARM64 Rust compilation, native C++/JNI packaging and APK contents; it does not execute the device Vulkan test.

## Next integration target

Phase 3.29 should move cache identity/revision and lease bookkeeping into Rust-owned generation-safe records, leaving C++ with opaque lease tokens and the Vulkan queue/fence boundary. It should also extend the device probe to cover multiple submissions with out-of-order fence completion and explicit orphan-release recovery.
