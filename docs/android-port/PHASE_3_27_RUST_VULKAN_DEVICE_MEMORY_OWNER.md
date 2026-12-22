# Phase 3.27 — Rust Vulkan Device-Memory Owner

## Scope

Phase 3.27 establishes a narrow Rust-owned Vulkan buffer-memory boundary while reusing the renderer's already-created Vulkan device. It does not create a second Vulkan instance/device and does not transfer destruction ownership of the renderer's VkInstance, VkPhysicalDevice, VkDevice, queues, surface, or swapchain.

## Implemented

- Added a C ABI context that borrows the renderer's existing dispatchable Vulkan handles and loads Ash dispatch tables against those handles.
- Rust creates and owns each VkBuffer/VkDeviceMemory backing through AshVulkanBufferMemoryBackend; the renderer retains ownership of the Vulkan device itself.
- Allocation identities include a generation-safe resource ID, guest GPU virtual address, logical size, and access mode. The trusted C++ adapter receives the native VkBuffer handle only alongside the complete allocation identity and actual memory-requirements size.
- Rust performs the synchronous CPU upload and required non-coherent flush before publishing the allocation record.
- Release validates the ABI version, reserved bytes, generation-safe identity, native handle, and actual allocation size against the live Rust allocation before destruction. Stale or forged release tokens fail closed.
- VRAM accounting now uses the backend's actual backing allocation size. The default trait method preserves exact-size backends; Ash reports VkMemoryRequirements::size.
- A regression test covers padded backing sizes and proves an over-budget allocation rolls back its Vulkan-style backing, mapping, pins, and accounting.
- The Android Vulkan surface diagnostic creates the Rust memory context over its own live device, allocates a test buffer, rejects a forged release token, releases the real token, and reports the bridge status in its JSON result.
- Android package identity advances to version code 115 / 0.76.38-phase-3.27-shared-vulkan-memory-owner.

## Ownership and synchronization

The Rust context must be destroyed before the borrowed Vulkan device. All Rust allocations must be released first; context destruction returns busy while any allocation or Rust-tracked submission reference remains. The current smoke test allocates and releases synchronously and does not enqueue GPU work.

The C++ renderer remains responsible for queue submission and real Vulkan fence completion. Its existing guest-buffer lease system continues to protect live draw-buffer resources. The Rust internal submission tracker is not yet wired to the renderer's live queue/fence serials.

## Explicitly not completed

- The production GuestBufferCache and Maxwell draw-submission path still use their existing C++ allocation/cache implementation; this phase proves the Rust allocator can operate on the same device, but does not yet replace those live draw allocations.
- Real GPU submission prepare/commit/complete calls are not yet forwarded into the Rust memory manager.
- Tegra physical page-table/PTE behavior, compressed/tiled resource layouts, guest image/texture ownership, and GPU cache policy remain unimplemented.
- No claim of title-session rendering, Maxwell/NVN game rendering, or playable-game execution is made by this phase.
- The bridge smoke test still requires execution on an Android device; CI validates Rust host tests, Android ARM64 compilation, native entry points, APK assembly, and packaged libraries, not the device runtime result.

## Verification gates

Do not merge unless the latest commit on this branch passes both the Rust guest-runtime workflow and the complete ARM64 APK packaging/verification job. On-device acceptance should confirm rustSharedDeviceMemoryBridgeStatus == 0 and rustSharedDeviceMemorySmokeTestPassed == true in the Vulkan surface diagnostic.
