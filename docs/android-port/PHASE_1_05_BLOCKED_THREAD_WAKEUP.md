# Phase 1.05 — blocked-thread wakeup and scheduler re-admission

## Purpose

Phase 1.05 connects a synchronous blocked-service outcome to the process
lifecycle and FIFO scheduler. It adds the missing post-SVC Ready → Blocked
transition and a scheduler-owned Blocked → Ready queue-admission operation.

## Implemented contract

- A service may request `Blocked` only through an explicitly registered
  dispatcher callback. The executor persists the callback's x0-x7 result
  registers, post-SVC PC and exit record before marking the thread Blocked.
- The process remains quiescent/Ready while a thread is Blocked; the blocked
  thread is not left in the ready queue.
- Other Ready threads continue to execute normally.
- `wakeBlockedThread` verifies process Ready, the target thread Blocked, and
  absence of an existing ready entry.
- Queue admission is reserved before the executor performs Blocked → Ready.
  If the executor rejects the resume, the scheduler removes the reserved queue
  entry and leaves the thread blocked.
- A successful wake adds exactly one ready entry. Repeated wakeups, wakeups
  for unknown/non-blocked threads, and wakeups after process termination are
  rejected.
- The saved post-SVC guest context is resumed from its saved PC, with register
  values preserved across the blocked interval.
- ExitProcess retires Blocked and Ready thread records, clears scheduler
  entries, and releases all process execution resources; subsequent wakeups
  are rejected.

## Validation

The host-native scheduler/session tests cover Ready → Blocked service
transitions, context persistence, peer progress while blocked, a condition
signal event, wake-queue reservation rollback when the executor rejects resume,
exactly-once wake admission, resume and continuation, process exit while a
thread is blocked, Ready-peer retirement, queue cancellation and post-stop
wake rejection.

The Android ARM64 diagnostic executes a controlled static ELF through
`GuestProcessExecutor` and `GuestRoundRobinScheduler`. It checks one thread
blocking while a peer yields and exits, a condition-domain signal waking the
blocked thread, duplicate-wakeup rejection, post-SVC PC/register restoration,
and ExitProcess while a second process has both Blocked and Ready threads.

## Explicit limitations

The SVC used to request a blocked outcome and its callback are controlled
fixtures, not a newly assigned Horizon SVC number or WaitSynchronization ABI.
The condition domain supplies a deterministic wake event only; this does not
connect Horizon handle tables, kernel synchronization objects, timeout
conversion, cancellation ABI, wait-all/wait-any semantics, priority inheritance
or timer/reschedule interrupts.

The scheduler remains a single-host-thread cooperative FIFO model, not
Horizon `KScheduler`. No real Switch workload or commercial game compatibility
is implied.
