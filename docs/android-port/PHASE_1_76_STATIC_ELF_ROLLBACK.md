# Phase 1.76 — exception-safe static ELF mapping rollback

## Finding

The static ELF64/AArch64 loader appended mapped guest addresses to a vector only after each successful PT_LOAD map. That append could allocate after the address space had already changed. Later segment-buffer allocation could also throw after earlier mappings existed. The explicit failure paths performed rollback, but exceptions could bypass those paths.

## Change

- Reserve a rollback journal sized for all loadable segments plus the guest stack before the first mapping.
- Use a scope-bound guard to unmap successful mappings in reverse order on every early return and exception.
- Record the stack mapping and disarm rollback only after all image and stack mappings succeed.
- Catch allocation and unexpected exceptions, clear partially populated load-result metadata, and report a bounded loader failure.
- Make diagnostic error assignment best-effort so reporting an allocation failure cannot itself escape the loader.

## Validation and limits

The existing static ELF64/AArch64 positive and malformed-image regression suite remains the automated validation. This patch does not claim deterministic allocator-failure injection; it makes the mapping journal non-allocating after the first mapping and provides exception rollback for throwing operations.

This hardens the existing ET_EXEC loader only. It does not add PIE/ET_DYN, NSO/NRO, dynamic linking, TLS, NPDM authentication, or complete Horizon process loading.

## Regression-run stability

The unified CPU stress suite also establishes one successful concurrent writer operation before the reset loop begins. This prevents a fast reset loop from keeping the executor empty for every writer attempt on heavily loaded CI runners, while preserving reader/writer/reset overlap for the rest of the workload.
