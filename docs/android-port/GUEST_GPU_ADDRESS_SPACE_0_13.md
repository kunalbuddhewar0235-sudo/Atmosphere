# Guest GPU address-space foundation — Phase 0.13

## Scope

This phase adds a bounded, host-owned byte-region map for 40-bit guest GPU virtual addresses. It is a prerequisite for later vertex/index buffer translation, not a complete Tegra GPU MMU implementation.

The current implementation:
- copies supplied bytes into owned host memory;
- rejects null sources, empty ranges, address overflow, and ranges outside the 40-bit address space;
- rejects overlapping mappings and limits the map to 256 regions;
- supports exact-base unmapping;
- supports reads wholly contained in one mapped region;
- rejects unmapped reads and reads spanning multiple regions;
- keeps region lookup deterministic by sorting mappings by guest base.

## Explicit non-goals

This is not Switch GPU page-table emulation, not a physical-memory alias model, and not a guest process memory reader. It does not infer Tegra page sizes, PTE flags, compression, cache attributes, sparse residency, or address-space context. It does not yet consume game memory or submit a Maxwell draw to Vulkan.

## Validation

Host-native tests cover contained reads, adjacent mappings, overlap rejection, cross-region reads, null/empty input, 40-bit range bounds, unmapped reads, unmapping, and reset behavior.

## Next required work

1. Reconstruct and test the guest GPU virtual-address translation and page-table semantics from primary evidence.
2. Define guest allocation ownership and synchronization with CPU writes.
3. Add safe vertex/index fetch validation using typed Maxwell state.
4. Only then translate supported draw state into Vulkan buffers and pipelines.
5. Keep all GPU submission disabled until the above checks and shader/descriptor semantics are complete.
