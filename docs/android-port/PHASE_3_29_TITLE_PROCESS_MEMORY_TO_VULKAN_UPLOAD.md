# Phase 3.29 — Title Process Memory to Rust Vulkan Upload

## Integrated foundation

This phase builds on the already-merged authenticated title runtime, process-owned GuestMemory, Tegra GPU allocation manager, shared-device Ash backend, Rust-backed GuestBufferCache and Rust submission/fence lifecycle.

The new bridge can copy one bounded readable range from a retained authenticated title session into the Rust Vulkan manager's persistently mapped VkDeviceMemory. It captures the guest-memory region revision together with the bytes and returns a generation-safe Rust GPU allocation token plus the content revision.

## Implementation

- GuestMemory now exposes read_with_revision and read_revision. Reads validate guest read permissions and require the requested range to remain inside one logical guest-memory region, so a single revision describes the full byte range.
- GuestProcessSessionCoordinator and AuthenticatedTitleRuntime expose revisioned reads only through the exact live process token and title-session lifecycle.
- android_title_session owns the registry lock while taking the snapshot. That serializes the snapshot against title CPU slices and process teardown.
- GpuMemoryBackend has a scoped direct-write callback. The Ash Vulkan backend gives the callback a temporary mutable slice over the already-mapped VkDeviceMemory; it does not create a second large host snapshot Vec.
- TegraGpuMemoryManager marks the written range dirty even when a source callback fails, because a failing source may have populated a prefix. The failed allocation is retired. Successful uploads are flushed using the existing non-coherent atom-size handling before the allocation token is published.
- The C ABI exposes peanuts_rust_gpu_memory_allocate_from_title_session. The trusted C++ header declares this entry point alongside the title-session revision/read API.
- Snapshot length is capped at 64 MiB per call. Allocation handles, access bits, output structures and revisions are validated/zeroed on failure.
- Regression tests cover guest read permissions, revision increments, unmapped/cross-region rejection, dirty tracking after a partially failed source callback, and successful direct writes being flushed before submission.
- Android package identity advances to version code 117 / 0.76.40-phase-3.29-title-memory-vulkan-upload.

## Address-space boundary — important

The source address accepted by this phase is a CPU guest virtual address in the authenticated title's GuestMemory. The returned GPU virtual address belongs to the Rust renderer-side TegraGpuMemoryManager allocation.

This is **not** yet a guest Tegra GPU-VA/PTE translation layer. It does not resolve Maxwell vertex/index GPU virtual addresses back to CPU GuestMemory through NVMap/MapBufferEx mappings. It also does not replace the existing C++ GuestDrawRuntime guest-address-space bookkeeping or add a caller to the live Maxwell draw path. The new FFI provides the permission-checked low-copy transfer primitive for that next integration step; it must not be treated as proof that title-session draws are already being rendered.

The current Maxwell draw bridge still consumes the existing GuestDrawRuntime snapshots. The actual game-rendering pipeline, title GPU mapping services, texture/image resources, complete shader translation and playable-game execution remain future work.

## Ownership and synchronization

The Rust GPU manager owns the new VkBuffer/VkDeviceMemory backing, guest-side allocation generation and mapped-write dirty range. The existing renderer continues to own the borrowed VkDevice, queue submissions and fence serials. The Phase 3.28 submission bridge remains responsible for pinning allocations through the corresponding completion fences.

A title snapshot is an immutable point-in-time copy. Guest CPU execution may proceed after the session-registry lock is released; the captured content revision identifies the bytes uploaded by this call. Cache integration must key the result by title-session identity, source CPU guest address/range and captured revision, not by an unqualified numeric address.

## Verification and remaining acceptance

The Rust unit/integration suite, host static-library build, Android ARM64 core build, Rust NativeActivity build and full debug APK verification are required for CI acceptance.

The shared-device upload itself still requires an on-device runtime test. No device result or playable-game result is implied by a successful compile/package workflow.
