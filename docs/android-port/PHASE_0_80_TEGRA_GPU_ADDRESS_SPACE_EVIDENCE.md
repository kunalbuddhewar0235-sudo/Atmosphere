# Phase 0.80 — Tegra GPU Address-Space Evidence and Validation

## Scope

This phase strengthens the host-side metadata model for the Switch `nvhost-as-gpu` address-space lifecycle. It does **not** implement Tegra hardware page tables, PTE encoding, GPU MMU walks, cache maintenance, compression metadata, or hardware command execution.

## Source-backed operation model

The Switchbrew GPU and NV services references document the following observable interface-level operations:

1. An address-space device instance represents a GPU address space.
2. VA regions are reported with an offset, page size, and page count.
3. `NVGPU_AS_IOCTL_ALLOC_SPACE` reserves pages in that address space.
4. `NVGPU_AS_IOCTL_MAP_BUFFER` / `MAP_BUFFER_EX` maps a handle-backed memory object into the address space.
5. `NVGPU_AS_IOCTL_UNMAP_BUFFER` removes a mapping.
6. `NVGPU_AS_IOCTL_FREE_SPACE` releases a VA reservation.
7. A channel is bound to an address space; the documented interface does not permit moving an already-bound channel to another address space.
8. The Switchbrew reference notes that an unaligned mapping size causes a panic, but does not establish a universal page-granularity rule for every region/page-size combination. This project therefore does not infer one from the metadata model.

References:
- https://switchbrew.org/wiki/GPU
- https://switchbrew.org/wiki/NV_services

## Implemented model boundary

`TegraGpuAddressSpace` currently models:
- caller-supplied VA region geometry;
- non-overlapping VA region registration;
- handle-backed allocation metadata;
- VA reservation within a compatible reported region;
- fixed-offset mapping into an existing reservation;
- overlap and backing-allocation bounds rejection;
- mapping resolution to a memory handle and byte offset;
- lifecycle ordering: mappings must be removed before reservations or backing handles are released.

The model intentionally does not assign hardware page-table formats or permission bits. Mapping granularity, cache policy, compression kind, physical-page identity, and page-table construction remain outside this phase unless supported by additional Switch-specific evidence.

## Phase 0.80 regression additions

The host-native address-space test now additionally checks:
- VA-region arithmetic overflow rejection;
- backing-allocation overrun rejection before mapping state changes;
- mapping attempts outside a reservation;
- GPU-VA range overflow rejection;
- resolution at the final mapped byte;
- rejection of a resolve that crosses the mapping end;
- rejection of zero-length resolution;
- refusal to free a reservation while it remains mapped;
- successful unmap, reservation release, and backing-handle release in order.

These are metadata-model invariants. They are not a claim of hardware GMMU validation.

## Exit criteria

- The expanded `tegra_gpu_address_space_test` passes with warnings treated as errors.
- The complete existing host-native regression suite passes.
- Android ARM64 native library and APK build pass.
- Existing on-device CPU/ELF and Vulkan diagnostic baselines remain unchanged.

## Explicitly not claimed

- Tegra GPU page-table or PTE implementation;
- GPU MMU translation or TLB behavior;
- Switch hardware page size selection beyond caller-supplied region metadata;
- NVN allocation behavior in all cases;
- real Maxwell command execution;
- real Switch game rendering or compatibility.
