# Phase 1.55 — Bounded scheduler retry work

## Finding

Phase 1.54 made retry-queue rotation constant-time, but both retry loops could still visit every pending item in a single scheduler turn. A large backlog could therefore spend unbounded-in-practice maintenance time before the scheduler reached a guest execution slice.

## Changes

- Limit pending exited-thread reap retries to 8 per scheduler turn.
- Limit deferred synchronization-wake retries independently to 8 per scheduler turn.
- Preserve FIFO retry rotation; untouched entries remain queued for later turns.
- Keep the limits separate so a backlog in one retry class cannot consume the other's retry allowance.
- Expose the fixed limits as named compile-time constants for tests and maintainability.

## Regression coverage

- Build more pending reaps than the per-turn quota, inject transient failures, and assert exactly the quota is retried in one turn.
- Build more deferred synchronization wakes than the per-turn quota, assert the first bounded turn leaves the backlog intact, and verify a later turn resumes only the next quota.
- Retain the Phase 1.54 FIFO ordering, retry, stale-ticket, and reclamation tests.

## Device constraints

The scheduler performs at most 16 pending retry attempts per turn across these two queues, plus normal queue maintenance and at most one guest slice. This bounds retry work without adding threads, timers, allocations, or frame-rate overrides. The quota is a scheduler-work limit, not a wall-clock guarantee.
