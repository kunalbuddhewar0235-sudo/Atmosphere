# Peanut Atmosphere — Phase 3.38 handoff

**Scope:** integrate the bounded Rust Vulkan memory-block pool into the production GpuMemoryBackend allocation path and harden free-range bookkeeping.

## Branch and ancestry

- Base branch: android/accelerated-integration-staging
- Staging base at start: 0c9c264001f136a05f78c9e3f9d7515ca88f948c
- Included Phase 3.37 parent: a3c9d41fb9d2b873b78556c17cecf3c20dee723d
- Feature branch: rust/phase-3.38-vulkan-memory-pool-integration
- No staging ref update, force push, rebase, or rewrite of existing commits is part of this phase.

## Issues found

1. Phase 3.37 introduced VulkanMemoryBlock and reserve_memory_range, but GpuMemoryBackend::allocate still used the removed one-allocation-per-buffer fields and did not call the pool.
2. CPU reads and writes still referenced the old per-backing mapped pointer rather than the shared block mapping and suballocation offset.
3. Buffer bind alignment, guest-requested alignment, and non-coherent atom boundaries were not combined for suballocation reservations.
4. Free-range release needed to reject duplicate/overlapping releases atomically and coalesce both adjacent ranges safely.

## Changes in Phase 3.38

- Route buffer backing creation through the bounded shared pool, with dedicated-block fallback.
- Bind each buffer at its selected block offset.
- Query Vulkan 1.1 buffer requirements2 and route buffers marked requiresDedicatedAllocation to a VkMemoryDedicatedAllocateInfo-backed allocation outside the shared pool.
- Keep one persistent mapping per memory block and apply the backing offset to CPU read/write operations.
- Use the absolute device-memory offset for flush/invalidate ranges.
- Report the atom/alignment-padded reserved range through the trusted native-resource ABI so the C++ renderer and Rust VRAM manager charge the same per-buffer size.
- Align both suballocation starts and reserved sizes to the LCM of Vulkan requirements alignment, caller alignment, and nonCoherentAtomSize.
- Charge the guest GPU memory budget for each backing's padded reserved suballocation size.
- Remove a shared pool block from the backend and unmap/free its VkDeviceMemory once its final backing is released; retain blocks with live suballocations. The trim check takes the pool lock before checking the free-range map to avoid racing a concurrent reservation.
- Add deterministic host regressions for splitting, aligned reuse, two-sided coalescing, duplicate/overlapping release rejection, bounds, overflow, and alignment helpers.
- Reserve the worst-case shared-pool block footprint explicitly: up to 1/32 of the caller's GPU budget (rounded down to 4 MiB blocks, capped at 64 MiB) is set aside from the live suballocation budget. This prevents partially filled pool blocks from exceeding the physical device-memory cap.
- Add a budget-boundary regression for pool reserve sizing.

## Validation and boundaries

- Source-level checks: old backing constructor and old per-backing mapped-pointer references removed; pool path and host regression cases present.
- Rust host and Android ARM64 CI: pending after this commit.
- No physical-device Vulkan execution or Nothing Phone 3a measurement has been performed by this phase.
- No claim of gameplay compatibility, native-resolution performance, or sustained thermal stability is made.
- The overall guest-memory subsystem remains open until device memory-pressure handling, resource lifetime under real queue fences, Android lifecycle teardown, and A059 runtime behavior are validated.

## Next

Inspect the exact-head CI results for this PR, correct any failures on the feature branch, then verify staging CI after merge before starting another memory phase.

## Renderer bridge fix

The offscreen C++ Vulkan renderer previously created a Vulkan 1.0 instance and used the VulkanDeviceResourceManager overload that omitted VkInstance. That prevented GuestBufferCache from creating its Rust Vulkan memory context and did not guarantee availability of core Vulkan 1.1 buffer requirements2. The renderer now requests Vulkan 1.1 after checking loader and physical-device support, passes the existing VkInstance into the device-resource manager, and fails clearly on unsupported Vulkan 1.0 devices. This activates the Rust memory backend in the renderer path and makes its Vulkan 1.1 requirements query valid.

## Exact reservation release validation

The free-range allocator now maintains a separate exact live-reservation ledger. `release_range` accepts only an offset and byte length that exactly match a live reservation. Partial, wrong-sized, duplicate, overlapping, and out-of-bounds returns are rejected without exposing occupied bytes to future allocations. A focused regression verifies that invalid releases leave the pool unchanged.

The Rust Android Vulkan physical-device chooser now rejects devices reporting an API version below Vulkan 1.1 before considering extensions or queue families, matching the requirements2/dedicated-allocation backend's core-API dependency.
