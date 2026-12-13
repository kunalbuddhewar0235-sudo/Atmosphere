# Phase 1.52 — Indexed scheduler queue membership

## Finding

The scheduler kept FIFO order in deques but used linear scans for ready-thread membership, pending synchronization-wake deduplication, and pending-reap deduplication. These checks are on scheduler admission and wake/reap paths, so bursts of runnable or deferred threads could repeatedly scan queues.

## Changes

- Keep FIFO order in the existing deques and add compact unordered-set membership indexes.
- Make ready-thread duplicate checks and contains() average O(1).
- Make pending synchronization-wake and pending-reap deduplication average O(1).
- Update indexes transactionally with queue insertion, failed wake rollback, dequeue, completion, termination cleanup, and terminal clear.
- Preserve the existing FIFO queue order, bounded retry attempts, and fairness rotation.
- Keep explicit queue removal for thread termination; this phase does not claim O(1) arbitrary deque erasure.

## Regression coverage

- Enqueue 96 runnable threads, reject duplicate admission, and verify FIFO execution while each thread is requeued.
- Remove and re-admit a queued thread, then clear the scheduler and verify all membership lookups are empty.
- Retain existing deferred-wake retry, stale-wake cancellation, and pending-reap fairness tests.

## Device constraints

The deques remain the authoritative FIFO ordering structures. The additional hash indexes trade a small amount of process-local metadata for average O(1) membership checks and deduplication, with no per-frame polling, host worker threads, timers, or forced frame-rate changes.
