# Phase 2.14 — stale resolved GPU mapping generation regression

## Gap covered

A GPU address-space resolver returns a value snapshot. The mapping can later be unmapped and the same GPU VA and numeric memory handle reused. A stale snapshot must not become authority to read the replacement allocation.

## Regression

The test resolves a range, retires the mapping and backing allocation, then recreates both with the same numeric handle and GPU VA but a different allocation generation. It verifies:

- The old resolved mapping is rejected with `guestGpuAllocationGenerationMismatch`.
- A failed stale read leaves the caller's destination bytes unchanged.
- A fresh resolution reads the new allocation contents.
- Final unmap, reservation release, unregister and backing-memory retirement leave no tracked allocation or mapping behind.

## Scope and constraints

This exercises the repository's generation-qualified host-side GPU memory metadata and read-lease contract. It does not implement or infer Tegra hardware GMMU page tables, PTE formats, mapping permissions, NVN address-space behavior, cache-coherency hardware rules, or GPU submission.
