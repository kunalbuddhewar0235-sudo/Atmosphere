# Tegra GPU address-space model — Phase 0.15

## Evidence basis

The Switchbrew NV services documentation describes `/dev/nvhost-as-gpu` and the following operations:
- `NVGPU_AS_IOCTL_ALLOC_SPACE`: reserves device-address-space pages; its request includes page count and page size, and its union carries either returned offset or requested alignment.
- `NVGPU_AS_IOCTL_FREE_SPACE`: releases an offset/page-count/page-size reservation.
- `NVGPU_AS_IOCTL_MAP_BUFFER_EX`: maps a memory handle with buffer offset and mapping size; its offset/alignment union carries the GPU VA.
- `NVGPU_AS_IOCTL_UNMAP_BUFFER`: unmaps by GPU VA.
- `NVGPU_AS_IOCTL_BIND_CHANNEL`: binds a channel to an address space.

Switchbrew also documents that an address-space fd is created by opening `/dev/nvhost-as-gpu`, and that a channel cannot later be rebound to another address space.

References:
- https://switchbrew.org/wiki/NV_services
- https://switchbrew.org/wiki/GPU

## Implemented in this phase

This is an evidence-scoped host-side model of the observable allocation/mapping contract:
- VA regions must be supplied explicitly using the page size and page count reported by the guest-side VA-region query; no page-size constants are hard-coded.
- Reservations use explicit page count, page size, and alignment inputs.
- Memory handles and allocation sizes are registered by the caller; no NvMap ioctl is fabricated here.
- Fixed-offset buffer mapping validates handle bounds and requires a previously reserved VA range.
- Address resolution returns a memory handle and byte offset within that allocation.
- Overlaps, overflow, unknown handles, freeing mapped reservations, and unregistering mapped objects are rejected.

## Explicitly unsupported / not claimed

- Hardware GMMU page-table construction and PTE bit definitions.
- Physical page allocation, physical aliases, page migration, sparse remap.
- Automatic GPU VA placement in MAP_BUFFER_EX and undocumented alignment semantics.
- Compression kinds, cacheability behavior, memory attributes, permissions, and CPU/GPU cache maintenance.
- NV ioctl wire serialization, kernel driver calls, channel binding, GPFIFO submission, Vulkan import, and game execution.

The documented `flags` bits and `kind` fields are intentionally not interpreted as access permissions. No permission bits or page-table format are inferred.

## Validation

Native tests cover region registration, overlap rejection, allocation with caller-supplied geometry, mapping bounds, address-to-buffer-offset resolution, overlapping mapping rejection, and lifetime ordering (unmap before free/unregister).

Phase 0.14's `GuestGpuMemory` implementation and Vulkan renderer are left unchanged.
