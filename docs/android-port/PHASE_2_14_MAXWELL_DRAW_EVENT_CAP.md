# Phase 2.14 — Maxwell draw-event storage ceiling

## Audit finding

The Maxwell B-state model stores pending draw triggers in a fixed 256-entry array and rejects a batch at the 257th trigger. The limit was enforced, but the value was embedded in the storage declaration and there was no explicit regression proving that overflow leaves the previous committed register/draw state untouched.

## Correction

- Expose the existing fixed limit as `MaxwellBState::kMaximumDrawEvents`.
- Use that named limit for the fixed-size draw-event array.
- Add a regression that commits a valid draw, submits a second batch with 257 draw triggers, expects `drawEventLimitExceeded`, and verifies the original committed state remains intact.

## Memory/device impact

Draw-event storage remains fixed at 256 entries. The change does not add allocations, copies, GPU submissions or guest-memory reads. It preserves bounded work and memory use for large pushbuffer batches on the Adreno 810 target.

## Scope

This verifies the current B197 draw-event bound only. It does not add unverified Maxwell methods, Tegra GMMU behavior, shader translation, command-buffer chaining, semaphores or live guest GPU submission.
