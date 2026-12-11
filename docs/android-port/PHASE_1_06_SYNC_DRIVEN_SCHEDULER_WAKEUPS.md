# Phase 1.06 — synchronization-driven scheduler wakeups

## Purpose

Phase 1.06 connects the existing deterministic `CooperativeSyncDomain` to the
FIFO guest scheduler. Synchronization events now provide an explicit scheduler
admission path, and thread/process termination retires synchronization state.

## Implemented integration

- `unlockMutexAndWake` forwards the domain's FIFO ownership-transfer result to
  the scheduler. A waiter becomes Ready only after the domain has assigned it
  mutex ownership and removed its blocked marker.
- `signalConditionAndWake` does not enqueue a condition waiter while another
  thread owns its associated mutex. The wake result with thread ID zero means
  that the signal was accepted but the waiter remains blocked for reacquisition.
- `waitConditionAndWake` forwards wakeups caused by releasing the associated
  mutex. This includes a different mutex waiter that is handed ownership while
  the condition caller itself remains blocked.
- `cancelConditionWaitAndWake` distinguishes immediate reacquisition from a
  waiter that must remain queued for the mutex.
- Duplicate wake events cannot add a second ready-queue entry.
- When a guest thread exits, its condition registrations and mutex wait entries
  are removed. Any mutexes it owned are handed directly to the next valid FIFO
  waiter, and those waiters are admitted through the scheduler.
- Host-side thread termination uses the same cleanup path. Terminating a waiter
  removes it without disturbing the current owner; terminating the owner wakes
  the next surviving waiter.
- Process stop or process fault clears the process-local synchronization domain
  along with the scheduler queue.

## Validation

The host-native scheduler regression covers:
- FIFO mutex waiters and scheduler admission after direct unlock handoff.
- Condition signal while its mutex is held, followed by wake only after
  reacquisition.
- A condition wait releasing its mutex and waking a different queued mutex
  waiter.
- Condition-wait cancellation while mutex reacquisition is still pending.
- Duplicate-wakeup rejection.
- Termination of a blocked mutex waiter.
- Termination of a mutex owner and transfer to the next surviving waiter.
- Thread-exit cleanup of mutex ownership and condition wait state.
- Process exit clearing all mutexes, conditions and blocked-thread records.

The Android ARM64 diagnostic runs a controlled static ELF through the actual
`GuestProcessExecutor` and `GuestRoundRobinScheduler`. It verifies a FIFO
mutex handoff caused by owner exit, a condition signal deferred until mutex
reacquisition, one-time queue admission, saved guest context across the wait,
and synchronization cleanup when each guest thread exits.

## Explicit limitations

The blocked service is an explicitly registered diagnostic callback, not a
newly assigned Horizon SVC number. `CooperativeSyncDomain` remains a
deterministic host-side model, not a Horizon kernel object implementation.
This phase does not implement Horizon handle tables, `WaitSynchronization`
ABI, wait-all/wait-any semantics, timeout conversion, cancellation ABI,
priority inheritance, timer/reschedule interrupts or kernel wait queues.

The scheduler remains single-host-thread cooperative FIFO scheduling, not
Horizon `KScheduler`. No commercial Switch title compatibility is implied.
