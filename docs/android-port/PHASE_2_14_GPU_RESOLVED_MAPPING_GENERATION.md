# Phase 2.14 — stale resolved GPU mapping generation regression

## Gap closed

The GPU address-space resolver returns a value snapshot. A mapping may be unmapped and the same GPU VA and numeric memory handle may later be reused. Consumers must not interpret an old resolved snapshot as authority to read the replacement allocation.

## Regression

The new test resolves a range, retires its mapping and backing allocation, then recreates both with the same numeric handle and GPU VA but a new allocation generation. It asserts that `TegraGpuBufferValidation::readResolvedMapping` rejects the old snapshot with `guestGpuAllocationGenerationMismatch`, while a newly resolved mapping reads the replacement bytes.

## Contract

This tests the existing generation-qualified backing-allocation contract. It does not model Tegra hardware GMMU page tables, PTE bits, or NVN address-space semantics.
