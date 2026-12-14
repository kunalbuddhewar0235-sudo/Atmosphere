# Phase 1.58 — Scheduler shutdown, reset, and thread-ID reuse safety

## Finding

The process executor resets its guest thread-ID allocator when a process is reset. The scheduler is a separate, longer-lived object and previously retained ready tickets, deferred synchronization wakes, and pending reap IDs until a terminal scheduler turn or explicit clear. If the executor was reset and recreated with the same numeric thread IDs before the scheduler observed a terminal state, stale queue work could be matched against new threads.

## Changes

- Added a nonzero lifecycle generation to GuestProcessSession; it advances on successful session creation and every reset.
- Exposed the generation through GuestProcessExecutor under its existing executor mutex.
- Made GuestRoundRobinScheduler detect generation changes at work/admission boundaries and clear ready, wake, and reap queue/index state before processing the new session.
- When the service-aware scheduler observes a generation change, it also resets the caller-owned cooperative synchronization domain so process-local mutex/condition state cannot leak into the next process.
- Kept queue ticket allocation monotonic across scheduler clears; no queue compaction or O(N) audit was added to normal guest slices.

## Regression coverage

- Verify invalid creation does not advance the session generation, while create and reset do.
- Populate ready tickets, a deferred sync wake, and a pending reap in one process.
- Reset and recreate the same executor with the same numeric guest thread IDs.
- Verify the first scheduler boundary returns Idle, all old queue/index counts are zero, the external sync model is empty, and no old planned thread exit executes against the new process.
- Explicitly re-admit a new thread with a reused ID and verify its own execution path works.

## Device constraints

The generation check is a single 64-bit read through the executor's existing serialization lock. Queue clearing occurs only when the process generation changes, not on normal guest scheduling turns. No forced frame rate, core affinity, or guest-memory budget changes are introduced.
