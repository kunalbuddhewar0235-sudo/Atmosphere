# Phase 1.56 — Bounded stale-ticket queue cleanup

## Finding

The retry-attempt quotas in Phase 1.55 did not bound all maintenance work. Ready-ticket and synchronization-wake queues could still scan stale entries without a per-turn limit, and threshold compaction rebuilt an entire deque in one enqueue or scheduler call.

## Changes

- Add a fixed 16-entry ready-queue visit budget per scheduler turn (including lifecycle-stale tickets), plus a 16-entry stale-ticket cleanup budget for deferred synchronization wakes.
- Remove full-deque compaction from ready and wake enqueue/retry hot paths.
- Retire stale entries incrementally from the FIFO head; preserve the original order of all active tickets. Failed wake admissions now remove their exact newly appended tail reservation instead of leaving avoidable ready-queue tombstones.
- Add QueueMaintenancePending so callers can distinguish incremental cleanup from a genuinely idle scheduler.
- Keep the independent Phase 1.55 retry-attempt quotas (8 reaps and 8 wake retries).

## Regression coverage

- Cancel 70 of 96 ready entries, re-admit one thread, and verify cleanup proceeds in four bounded turns before the first live thread executes. Also verify that 35 lifecycle-stale active tickets are scanned in chunks of at most 16.
- Create 35 deferred synchronization wakes, terminate those threads to leave stale wake tickets, then add a live deferred wake behind them.
- Verify failed immediate wake admissions leave no ready-queue tombstones, wake-queue cleanup consumes at most 16 stale entries per turn, and the live wake is eventually admitted and executed.
- Retain existing stale-ticket, FIFO, retry, cancellation, and fairness tests.

## Device constraints

This removes O(N) full-deque rebuilds from scheduler enqueue and retry hot paths. Stale cleanup is capped at 16 entries per turn per queue, while retry attempts remain capped at eight per retry class. No worker threads, timers, frame-rate overrides, or guest-specific assumptions are introduced.
