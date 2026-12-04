# Phase 0.57D — bounded guest CPU address space

## Goal

Provide a concrete, bounded guest CPU virtual-address mapping implementation for the Dynarmic A64 adapter. This is a host-side process-memory abstraction, not an implementation or reverse engineering claim about Horizon page tables. It is deliberately separate from the existing Tegra GPU virtual-address and GPU allocation code.

## Implementation

- `MappedGuestAddressSpace` implements the existing Dynarmic `GuestAddressSpace` callback boundary.
- Each instance owns its own mappings, providing process-level isolation at this abstraction boundary.
- Mappings use explicit read, write, and execute permissions. Data reads/writes and instruction fetches check their respective permissions.
- Mapping ranges are byte-granular host abstractions. No Switch page size, page-table layout, descriptor bits, TLB behavior, or alias semantics are assumed.
- Overlapping, zero-sized, overflowing, unmapped, and over-budget mappings are rejected.
- Reads and writes validate the complete requested range before copying, including accesses spanning adjacent mappings; a failed access does not partially modify or return data.
- Mapping protection can be changed only for an exact mapping base. Unmap and clear release backing storage.
- Backing memory is allocated only for requested mappings. The per-address-space budget defaults to 4 GiB and cannot be raised above that ceiling; it does not eagerly reserve or commit 4 GiB.
- Execute-only mappings can be instruction-fetched without granting ordinary data-read permission.

## Boundaries and limitations

- The 4 GiB cap is a host runtime safety budget, not a statement that this phase reproduces the Switch's complete physical-memory layout or every title's memory policy.
- This phase does not implement Horizon page tables, process creation, loader/ASLR, shared memory, memory aliases, demand paging, copy-on-write, IPC mappings, GPU mappings, cache maintenance, TLB invalidation, or code-cache invalidation wiring.
- Mapping changes are protected against concurrent access within one address-space object, but callers must still coordinate code mutation with Dynarmic execution and invoke the adapter's code-cache invalidation API when executable bytes change.
- The adapter remains disconnected from JNI, the Android application runtime, Horizon services/scheduler, and Vulkan submission. No Switch executable is loaded or run by this phase.

## Tests

The host-native regression test covers mapping overlap and overflow, budget enforcement, read/write/execute permission checks, little-endian instruction fetch, adjacent-range transfers, failed-access atomicity, per-instance isolation, protection changes, unmap, and clear.

Both Android CI workflows compile and execute this test as part of the host-native suite, and still build the pinned Dynarmic adapter for Android ARM64.

## Next gate

Before process loading, add a real ARM64 execution smoke test that executes a tiny controlled guest instruction sequence through Dynarmic with this address space, verifies architectural state and fault exits, and exercises code-cache invalidation. Horizon SVC and scheduler integration remain out of scope until that gate passes.
