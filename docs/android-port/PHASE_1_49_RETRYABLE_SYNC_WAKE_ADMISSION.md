# Phase 1.49 — Retryable synchronization wake admission

## Finding

The cooperative synchronization domain commits a condition signal, mutex unlock, or owner-termination handoff before the scheduler resumes the selected guest thread. If the executor temporarily rejects the Blocked-to-Ready transition, the mutex owner has already changed and the original wake result has been consumed. Without a scheduler-owned retry record, the selected thread can remain blocked indefinitely unless an external caller preserves and retries the thread ID.

## Changes

- Retain failed synchronization wake admissions in a scheduler queue deduplicated by guest thread ID.
- Retry only the queue entries present at the start of a scheduler turn.
- Rotate transient failures so a repeatedly unavailable thread cannot monopolize the scheduler; report `ThreadWakePending` rather than `Idle` when no runnable thread remains but a wake is still queued.
- Discard stale wake records for missing, exited, faulted, or never-started threads.
- Remove a thread's own pending wake when that thread is terminated, and clear all pending wakes when the scheduler discards its process-local queues at terminal process state.
- Route condition signals, mutex unlock handoffs, and thread-termination handoffs through the same retryable admission path.

## Regression coverage

- Reject a condition-signal wake once, then verify a later scheduler turn resumes and runs the waiter.
- Reject a mutex-unlock handoff wake once, then verify ownership and guest readiness converge.
- Reject a wake produced by owner termination, then verify the successor waiter is eventually scheduled.
- Repeat a wake failure with no runnable peer and verify the scheduler reports pending work rather than idle.
- Verify pending-wake records are drained after successful retry.

## Scheduling and device constraints

The retry queue is scheduler-owned and polled only at existing cooperative scheduler boundaries. It creates no host threads, timers, or per-frame work. A failed wake is rotated and unrelated ready threads still receive their bounded slices. This does not alter guest-native frame pacing or force any display FPS.
