# Phase 1.54 — Amortized O(1) scheduler retry rotation

## Finding

Phase 1.53 removed arbitrary queue erasure, but failed retry items were still moved to the back with `std::rotate`. That shifts the remaining deque elements on each retry, creating repeated linear work when many threads await wake or reap retries.

## Changes

- Replace pending-reap rotation with `push_back(front)` followed by `pop_front`.
- Replace pending synchronization-wake rotation with the same end-operation rotation while retaining the original active ticket.
- Perform the append before removing the head, so allocation failure leaves the original retry item intact.
- Keep retry attempts bounded to the number active at turn start; newly appended entries are not retried again in the same turn.
- Preserve FIFO fairness and existing stale-ticket invalidation/compaction behavior.

## Regression coverage

- Queue multiple pending reaps, inject repeated failures, and verify deterministic attempt order and eventual reclamation.
- Queue three deferred synchronization wakes, inject failures over multiple turns, verify the pending head and queue counts, and ensure all wakes eventually complete.
- Retain prior FIFO, stale-ticket, cancellation/re-admission, and compaction tests.

## Device constraints

Retry rotation now uses deque end operations rather than moving all remaining entries. The append is guarded so OOM does not drop the pending item. No new per-frame allocation, background work, host threads, timers, or frame-rate overrides are introduced.
