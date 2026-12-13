# Phase 1.50 — Amortized synchronization completion queue

## Finding

Completion acknowledgements previously erased the first element of a vector, shifting every remaining completion on every acknowledgement. Draining a burst of N completions therefore performed quadratic element movement. The runtime already reserves vector capacity for queued completions plus pending waits, so the optimization must preserve that reservation invariant.

## Changes

- Add a logical completion head index; peek and acknowledge operate on the active front in O(1).
- Clear and reset the vector/head when the active queue becomes empty while retaining allocated capacity.
- Compact acknowledged prefix entries only when a future append needs the physical tail capacity.
- Preserve outstanding completion reservations for every queued completion and pending wait.
- Update process-exit child-completion filtering to operate only on active, unacknowledged entries.

## Regression coverage

- Acknowledge one completion while later completions remain queued.
- Register additional waits while the queue has an acknowledged prefix.
- Complete the new waits and verify FIFO order and monotonic completion sequences.
- Verify vector capacity continues to cover active completions plus all outstanding waits.
- Verify the logical head resets when the active queue drains completely.

## Device constraints

This removes repeated O(N) shifts from completion delivery. It adds no threads, timers, polling, or frame-loop work. The existing serialized runtime ownership and completion ordering are unchanged.
