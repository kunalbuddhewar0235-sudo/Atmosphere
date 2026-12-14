# Phase 1.73 — process-manager token incarnation identity

## Finding

Process tokens previously identified their owner by manager address plus process ID. If a manager was destroyed and a new manager was constructed in the same storage, the replacement could receive the same first process ID. A stale token could then pass the pointer-and-PID ownership check.

## Correction

- Assign every manager instance a process-wide monotonic 64-bit incarnation ID.
- Store that ID in each move-only process token.
- Require manager pointer, incarnation ID and process ID to match for all lifecycle mutations.
- Clear the incarnation when a token is released.
- Preserve lock ordering and non-recycled process IDs within each manager.

## Regression coverage

The lifecycle test destroys a manager and reconstructs one at the exact same address. Both allocate PID 1; the old token must be rejected for start, terminate and release, while a fresh token works. Existing move-only, cross-manager, terminal-release and 2,048-cycle tests remain.

## Scope

This hardens host-side process ownership only. It does not implement Horizon process handles or change guest scheduling, address spaces, service ABI or SVC behavior.
