# Guest GPU memory synchronization — Phase 0.14

## Scope

This phase extends the Phase 0.13 host-owned 40-bit guest GPU byte-region map with a bounded CPU write path and explicit host-side synchronization.

Implemented behavior:
- The write API updates bytes wholly contained in one existing mapped region.
- Writes reject null sources, empty or overflowing ranges, unmapped addresses, and ranges crossing region boundaries.
- A failed write never partially modifies a region.
- A shared mutex protects region lifetime and byte storage: mapping, unmapping, clearing, and writes take exclusive ownership; reads and accounting queries take shared ownership.
- The existing 256-region limit, overlap rejection, deterministic base sorting, and 40-bit range checks remain in force.

## Validation

Host-native tests cover successful in-region writes, read-after-write visibility, cross-region write rejection, no-partial-write behavior, null and invalid ranges, unmapped writes, and existing map/unmap behavior. The Android CI workflow compiles and runs these tests before lint and ARM64 APK assembly.

## Explicit non-goals

This remains a host-owned software byte map, not a Tegra GMMU implementation. It does not implement page tables, PTE permissions, physical-memory aliases, page sizes, GPU cache maintenance, CPU/GPU cache coherency, sparse residency, DMA, GPU submission, or Switch game execution. The mutex serializes host API access only; it is not a substitute for Vulkan fences, semaphores, mapped-memory flush/invalidate operations, or device cache management.

## Next evidence gate

Before adding guest virtual-to-physical page translation, collect and cross-check primary evidence for the exact Switch GPU address-space model and relevant NV services/ioctl behavior. Record each assumption, source, confidence, and unresolved detail. Do not infer page-table formats or permissions from the 40-bit address width alone.
