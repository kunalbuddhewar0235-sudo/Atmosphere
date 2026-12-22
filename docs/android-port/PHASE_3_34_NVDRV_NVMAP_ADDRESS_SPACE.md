# Phase 3.34 — Rust NvMap and nvhost-as-gpu lifecycle

## Implemented in this phase branch

- Models Horizon SVC 0x03 SetMemoryAttribute, including the Switch Uncached and PermissionLocked bits, page-range validation, all-or-nothing updates and PermissionLocked enforcement.
- Dispatches SVC 0x03 through the authenticated guest process scheduler using the SVC register ABI and Switch kernel result values.
- Adds atomic multi-region installation, fixed-address GPU VA reservations, batch reservation release and exact VA-region teardown to the Rust Tegra address-space manager.
- Adds a bounded Rust NvMap subset: CREATE, ALLOC, FREE, PARAM, GET_ID and FROM_ID, with allocation identity generations, refcounts, access checks and mapping-count protection.
- Adds a bounded Rust nvhost-as-gpu subset: ALLOC_AS_EX, GET_VA_REGIONS, ALLOC_SPACE, FREE_SPACE, MAP_BUFFER_EX, UNMAP_BUFFER and BIND_CHANNEL.
- Connects the ioctl manager to the authenticated per-title Rust runtime and exports open/ioctl/close through a bounded C ABI, Android JNI and Kotlin declarations.
- Adds regression coverage for raw ioctl encodings, Uncached gating, NvMap references, VA region setup, the end-to-end allocate/reserve/map/unmap/free path, and rejection of a second address-space FD.

## Explicit limits

This is a guest ioctl backend behind the current authenticated-title session boundary, not yet a complete HIPC/TIPC nvdrv service implementation. The runtime currently accepts one /dev/nvhost-as-gpu FD per title because the shared GPU VA manager does not yet have independent address-space namespaces. The backend rejects a second FD rather than aliasing it.

NvMap allocations backed by a guest CPU virtual address marked Uncached are supported. Zero-address transfer-memory/physical allocation, NvMap DMA/heap behavior, ioctl2/ioctl3 inline buffers, Remap, arbitrary nvhost devices, syncpoint/event services, hardware Tegra PTEs, and cache-maintenance semantics remain unsupported and fail closed or are not exposed.

The current renderer still does not submit translated game draws through a complete NVN/Maxwell shader pipeline. This phase connects guest GPU allocation and VA lifecycle; it does not make commercial titles playable.

## Validation gate

Do not merge this branch until the Rust core tests, host build, Android ARM64 build, JNI/native packaging and APK verification pass on the exact PR head. Passing CI is not a device smoke test.
