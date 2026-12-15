# Phase 2.14 — generic Maxwell register-state atomicity

## Finding

The generic `RegisterState::apply` preflighted protocol limits, but then updated the live unordered map. An allocation failure during insertion could leave an earlier subset of a batch visible even though the operation did not complete.

## Change

- Preflight write-counter overflow.
- Validate every method write and register-capacity requirement before publication.
- Apply the batch to a candidate map and swap only after all writes succeed.
- Convert `std::bad_alloc` into `allocationFailure` while preserving previously committed state.
- Add regressions for a mixed update/insert batch rejected by capacity and for a malformed later write.

## Scope

This is atomic generic diagnostic register storage. It does not add Maxwell register semantics, shader translation, GPU command submission or a Tegra GMMU page-table model.
