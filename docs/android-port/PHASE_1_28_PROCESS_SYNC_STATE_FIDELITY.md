Phase 1.28 — Process synchronization lifecycle fidelity

## Finding

The previous process handle was represented by a generic signal object. It had no process lifecycle state, so ResetSignal could clear the signal after process exit. That could make an exited process appear unsignaled and allow a later WaitSynchronization to block instead of completing immediately.

## Source contract

The Switchbrew SVC reference describes Process handles as signaled when process state changes. ResetSignal may clear a pending process-state notification while the process is not Exited. Once the process enters Exited, it remains permanently signaled and ResetSignal returns ResultInvalidState (0xFA01).

Reference: https://switchbrew.org/wiki/SVC#ResetSignal

## Changes

- Added a typed GuestProcessSyncObject with explicit Created, Running, and Exited states.
- Kept process lifecycle state separate from the resettable state-change notification.
- Modeled the Created -> Running transition as a real transition that publishes a resettable notification.
- Added typed process-handle resolution and a terminal process-exit operation.
- Made Exited permanently signaled; repeated termination, later state-change signaling, and ResetSignal cannot revive or clear it.
- Preserved shared process-object identity across duplicated handles.
- Ensured process termination completes blocked waiters once, including when the handle used to submit the wait has been closed but a duplicate remains open.

## Regression coverage

The native runtime regression covers:

- ResetSignal on a running process with no pending notification returns InvalidState.
- The Created -> Running transition publishes one notification shared by duplicate handles.
- Repeated start attempts do not create duplicate transitions or completions.
- A blocked wait retains the process object after its original handle is closed.
- Terminating through a surviving duplicate wakes the waiter exactly once.
- Repeated termination and post-exit ResetSignal/state-change attempts cannot clear the permanent exited signal.
- A wait submitted after process exit completes immediately.
- Closing the final alias leaves no open handle, pending wait, or queued completion.

## Validation boundary

This phase models the Created-to-Running-to-Exited lifecycle needed for process synchronization. It does not yet model the full Horizon ProcessState enumeration, additional suspend/crash/debug transitions, crash-state metadata, or process-manager ownership and PID lookup. This is host-side runtime contract validation, not evidence of complete Horizon process implementation or commercial game compatibility.
