# Phase 3.32 — authenticated title GPU-VA to Maxwell buffer cache

## Purpose

Connect the authenticated Rust title process's software Tegra GPU virtual-address map to the existing Maxwell pushbuffer decoder, vertex/index resource acquisition and Rust-owned Vulkan guest-buffer cache.

This is an incremental integration milestone. It does not implement Tegra hardware page tables, the full nvhost GPU service model, Maxwell shader translation, or a complete installed-app game-launch/render loop.

## Implemented boundary

- Rust `GuestGpuMemoryMap` resolves a guest GPU VA to a process-owned memory handle, allocation generation and allocation offset.
- Rust returns the exact content revision for a bounded, readable GPU-VA range.
- Rust exposes an identity-checked read which verifies the same memory handle/generation/offset before copying bytes. A mapping change between identity query and copy fails closed.
- The title-session C ABI exposes both the identity query and the expected-identity read. The ABI layout is guarded by Rust self-checks and C++ static assertions.
- The C++ `TegraGpuBufferValidation` supports an external source callback. `GuestDrawRuntime` can use an authenticated title-session handle as the sole guest memory/GPU-VA source for Maxwell pushbuffer reads.
- `GuestBufferCache` has a title-GPU-VA ingress path. On a cache miss it calls the Rust Ash Vulkan allocator, which copies directly from the title's process-owned GuestMemory into persistently mapped Rust-owned Vulkan backing and flushes CPU writes before publication. The C++ bridge does not create an intermediate snapshot byte vector for the title vertex/index path.
- The cache key includes memory handle, allocation generation, allocation offset, byte length, content revision and the opaque title-session namespace. Reused numeric handles from a different title session cannot hit the first session's cache entries.
- The Maxwell vertex/index resource bridge chooses the direct path when given an authenticated-title `GuestDrawRuntime`. The synthetic C++ snapshot route remains available for deterministic legacy probes.
- `recordAuthenticatedTitlePushbufferDraws` is the top-level C++ engine entrypoint. It takes an authenticated title-session handle and pushbuffer GPU VA, resolves/records the batch through the existing pipeline resolver and keeps exact Rust-backed vertex/index leases in the draw report.

## Ownership and synchronization

- Rust owns the authenticated title process GuestMemory, GPU-VA metadata and Rust-backed Vulkan buffer allocations.
- C++ still owns the VkDevice/queue/command-buffer and pipeline-resolver boundary.
- This entrypoint records Vulkan draw commands into a caller-provided command buffer. It does not submit the queue, create a renderer fence, or advance fence completion.
- The caller must retain the returned `GuestPushbufferSubmissionReport` until the renderer's matching fence completes, then release the report and collect cache entries through the existing submission/fence path.
- Guest-memory mapping identity is checked before bytes are copied. Content revision returned from the actual direct upload is authoritative if guest memory is written after the initial cache metadata query.

## Verification and regression coverage

- Rust unit tests cover GPU-VA identity/revision resolution, stale mapping detection, expected-identity mismatch, zeroing on stale identity and same-address CPU GuestMemory remap rejection.
- C++ lease regression adds a title-session namespace isolation check: identical numeric handle/generation/offset/size values in two different title sessions are not equal cache keys.
- Exact-head GitHub Actions must pass Rust unit/integration tests, host library build, shader compatibility, Android ARM64 Rust/NativeActivity checks and full ARM64 debug APK assembly/manifest/JNI verification before merge.
- Android package identity for this candidate is version code 118 / `0.76.41-phase-3.32-title-gpu-va-maxwell-draw`.

## Explicitly not claimed

- The installed launcher or Android render loop does not yet invoke `recordAuthenticatedTitlePushbufferDraws`; this milestone provides the connected engine entrypoint and its data/lifetime path, not a user-visible playable game.
- It assumes the authenticated title session already has a valid Rust GPU-VA memory-object registration and mapping for the pushbuffer, vertex and index ranges. Automatic Horizon nvhost-AS/NVMap/MapBufferEx service integration is not implemented here.
- It does not construct hardware Tegra PTEs, emulate GPU page residency, compression/tile/cache attributes or page-table invalidation.
- It does not translate arbitrary Maxwell shaders or fully interpret NVN rendering state. The supplied pipeline resolver must return a compatible Vulkan pipeline.
- It does not implement complete GPU queue submission from the authenticated title scheduler.
- No physical Nothing Phone 3a game-render test or sustained-performance claim is included. APK CI proves compilation and packaging, not A059 runtime behaviour.

## Next milestone

**Phase 3.33 — drive the authenticated-title draw entrypoint from the renderer session and provide a controlled homebrew draw fixture.**

1. Connect a persistent renderer session to the authenticated title-session handle and current Vulkan render target.
2. Route supported Horizon GPU memory-allocation/map/unmap events into the Rust GPU-VA APIs.
3. Supply a compatible translated guest vertex/fragment pipeline from the Maxwell/NVN shader path.
4. Record and submit a controlled homebrew draw through the renderer's real queue/fence lifecycle, with the report retained until the fence completes.
5. Add device diagnostics for direct title upload/cache hits, mapping-generation mismatches, fence-retained resources and rendered output.
6. Validate on the Nothing Phone 3a only after exact-head CI is green. Do not claim retail game compatibility until an actual title reaches the complete path.
