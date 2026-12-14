# Phase 1.53 — Constant-time scheduler queue cancellation

## Finding

Phase 1.52 made scheduler membership checks average O(1), but removing a terminated or deferred-wake thread still erased its ID from a FIFO deque. That shifted remaining entries and made cancellation O(N).

## Changes

- Represent ready and pending synchronization-wake queue entries as `(threadId, ticket)` pairs.
- Keep the currently valid ticket in an ID-to-ticket hash index; cancellation invalidates the index entry in average O(1), without moving FIFO elements.
- Ignore stale tickets when dequeuing so a cancelled thread that is subsequently re-admitted cannot run at its old FIFO position.
- Retain in-place ticket rotation for failed wake retries, avoiding allocation during retry/fairness rotation.
- Compact stale queue entries only after a threshold, and clear an entirely inactive queue, bounding retained tombstones without putting O(N) work on each cancellation.
- Update pending counts to report active entries, not invalidated tickets. Preserve explicit FIFO ordering and existing pending-reap behavior.

## Regression coverage

- Cancel and re-admit several queued threads; verify their new tickets run at the tail, not at their prior locations.
- Cancel a large fraction of a 96-thread queue and verify threshold compaction bounds retained entries.
- Terminate a thread with a deferred wake, verify its wake ticket is invalidated, and confirm the stale entry is reclaimed without reporting a false pending wake.
- Retain existing bounded retry, wake failure rollback, FIFO scheduling, and terminal-clear tests.

## Device constraints

Cancellation no longer shifts the remaining scheduler or pending-wake deque. FIFO storage remains compact and contiguous in `std::deque`; the small ID-to-ticket indexes are maintained transactionally. Compaction is threshold-triggered and best-effort, so allocation failure leaves safe stale tickets rather than corrupting queue state. No host threads, timers, frame polling, or forced frame-rate changes are introduced.
