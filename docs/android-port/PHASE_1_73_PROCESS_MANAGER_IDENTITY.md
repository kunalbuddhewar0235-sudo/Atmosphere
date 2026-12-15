# Phase 1.73 — process-manager identity ABA hardening

## Finding

Guest process capabilities used a raw manager address plus PID. A token that outlived its manager could appear to belong to a replacement manager constructed at the same address if that manager reused the same first PID. This is an ABA capability-identity bug.

## Change

- Replace manager-address authority with a monotonically allocated 64-bit manager identity.
- Never reuse identities; identity exhaustion fails closed.
- Transfer and clear the identity with the move-only token and terminal release.
- Add a placement-new regression that destroys a manager, reconstructs one at the exact same address, reuses PID 1, and proves that the stale capability cannot mutate or release the new process.

## Scope

This hardens host-side process capability identity. It does not add Horizon process IDs, handle tables, scheduling, HIPC/TIPC, or a Switch title loader.
