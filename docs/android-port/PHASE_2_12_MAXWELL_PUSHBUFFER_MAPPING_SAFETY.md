# Phase 2.12 — Maxwell pushbuffer mapping safety

## Scope

Harden the mapped-allocation Maxwell pushbuffer ingestion boundary without inventing Tegra GMMU behavior or broadening the supported Maxwell method set.

## Change

- The command stream is read through the exact resolved mapping snapshot returned by command-list validation. It no longer resolves the guest GPU virtual address a second time, which could otherwise consume a replacement allocation if the VA were unmapped and reused between validation and read.
- The absolute decoded pushbuffer limit is enforced before GPU mapping validation and host allocation, even when a caller supplies a larger per-call limit.
- Host allocation failure is returned as a bounded command-ingestion error rather than escaping as an exception.

## Validation

- Regression coverage retains a validated mapping, replaces the backing allocation at the same guest VA, and verifies that reads through the stale mapping snapshot fail.
- A caller-supplied limit larger than the decoder's hard maximum is rejected before reading or allocating the command list.
- Existing packet decoding, method-state transaction and draw validation tests remain in place.

## Boundaries

This is still mapped-allocation ingestion, not hardware GMMU page-table translation, pushbuffer chaining, semaphore scheduling, NVN translation, shader translation or Vulkan submission.
