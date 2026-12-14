# Phase 2.14 — generic Maxwell register-state atomicity

## Finding

The generic RegisterState::apply preflighted protocol limits, but then reserved and updated the live unordered_map. A host allocation failure during an insertion could leave an earlier subset of the batch visible even though the operation did not complete.

## Change

- Preflight write-counter overflow.
- Validate every method write and register-capacity requirement before publication.
- Apply updates to a candidate map, then swap only after the whole batch succeeds.
- Convert std::bad_alloc into allocationFailure while preserving prior state.
- Add regressions for capacity overflow during a mixed update/insert batch and for an invalid later write.

## Scope

This is atomic generic diagnostic register storage. It does not add Maxwell register semantics, shader translation, command submission, or a Tegra hardware GMMU.
