# Phase 2.14 — Maxwell draw-event storage ceiling

## Audit finding

The Maxwell B-state model stores pending draw triggers in a fixed 256-entry array and rejects a batch at its capacity. This change names the existing bound and adds a regression proving overflow leaves previously committed draw/register state untouched.

## Correction

- Expose the existing fixed limit as `MaxwellBState::kMaximumDrawEvents`.
- Use the named value for the fixed-size draw-event array.
- Add a regression that commits a valid draw, submits 257 additional draw triggers, expects `drawEventLimitExceeded` and verifies the original committed state remains intact.

## Memory/device impact

Draw-event storage remains fixed at 256 entries. The change does not add dynamic draw storage, additional GPU submissions or guest-memory reads.

## Scope

This verifies the existing B197 model's bounded draw-event behaviour. It does not add unverified Maxwell methods, shader translation, command-buffer chaining or live guest GPU submission.
