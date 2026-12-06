# Phase 0.68: guest address-space isolation and memory boundaries

## Scope

Phase 0.68 validates the current host-backed guest CPU address-space abstraction. It does not implement Horizon page tables, Tegra GPU virtual memory, process privilege isolation, or a security boundary between Android processes.

## Host regression

The Dynarmic A64 native regression suite now creates two independent MappedGuestAddressSpace instances and maps the same guest virtual address in both. It verifies:
- Each address space retains its own initial bytes at the identical guest VA.
- A write through process A is not observable through process B.
- Per-address-space permission changes do not affect the other address space.
- Reads and writes crossing an unmapped end are rejected.
- Address arithmetic near UINT64_MAX is rejected.
- Unmap removes the mapping and accounting; remap receives zero-filled backing.
- clear() removes mappings and resets mapped-byte accounting without affecting the other address space.
- A mapping exceeding the configured budget is rejected without partial accounting.

## Device diagnostic

The Android app exposes a 64-cycle guest memory isolation test. Each cycle creates two independent address-space objects, maps the same guest VA with distinct byte patterns, verifies data independence, writes to one process and checks the other, checks boundaries and permissions, clears both spaces, and verifies zero mappings/bytes remain. The UI reports cycles completed and peak combined mapped bytes.

## Interpretation and limitations

A pass establishes behavior of this in-process host-backed mapping abstraction on the tested device. It is not a hardware-enforced security boundary: both address spaces are managed by the same application process. It does not establish Horizon process isolation, Switch MMU/page-table semantics, GPU virtual-address isolation, cache coherency, or commercial game compatibility.

The diagnostic is intentionally separate from the ELF execution test. It requires no selected ELF file.
