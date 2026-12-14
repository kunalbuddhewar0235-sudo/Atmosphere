# Phase 1.73 — static ELF mapping rollback safety

## Finding

The static ELF64/AArch64 loader recorded each successful PT_LOAD mapping with
`mappedBases.push_back()`. That journal append could allocate after the address
space had already been mutated. If allocation failed at that point, the just
created mapping could be absent from the rollback journal. Likewise, a later
segment-buffer allocation could throw after earlier PT_LOAD segments had been
mapped, escaping the previous explicit-failure rollback paths.

## Change

- Reserve rollback-journal capacity before the first address-space mutation.
- Use a scope-bound rollback guard that unmaps successful mappings in reverse
  order on every early return or exception.
- Record the guest stack mapping and disarm the guard only after the entire
  image and stack have been mapped successfully.
- Convert allocation and unexpected exceptions to explicit loader failure
  results, clear partially populated output metadata, and retain transactional
  address-space cleanup.

## Boundaries

This hardens the existing static little-endian ELF64/AArch64 ET_EXEC loader.
It does not add PIE/ET_DYN, NSO/NRO, dynamic linking, TLS, NPDM authentication,
or a complete Horizon process loader.

## Validation

The unified workflow compiles this loader with `-Wall -Wextra -Werror` and
runs its positive and malformed-image regression suite. The new guard ensures
that all successful mappings are journaled without allocation after the first
mapping. No device-specific memory-allocation failure injection is claimed.
