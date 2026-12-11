# Phase 1.04 — scheduler-mediated SVC handoff

## Purpose

Phase 1.04 connects the deterministic FIFO cooperative scheduler to the real
`GuestProcessExecutor` SVC boundary. The scheduler now owns the transition from
one bounded guest slice to a verified service result and applies requeue rules
from the resulting process/thread state.

## Implemented contract

- Queue admission requires the process to be `Ready` and the selected thread to
  be `Ready`; duplicate entries remain rejected.
- Terminal process states (`Stopped` and `Faulted`) clear the ready queue and
  cannot accept new work.
- Slice-budget exhaustion and the diagnostic SVC #0 yield continue to rotate
  the selected thread to the FIFO tail.
- A nonzero SVC is dispatched only after `runSlice` has returned and the
  executor is at a quiescent process boundary.
- A synchronous `Handled` service is requeued only after the executor confirms
  that the same thread remains `Ready`.
- `ExitThread` retires the selected thread and does not requeue it.
- `ExitProcess` retires every Ready/Blocked thread, clears the scheduler queue,
  and leaves the process stopped with its JIT adapters/processor slots released.
- Unsupported SVCs leave the process faulted, clear all queued work, and retire
  the process's JIT adapters, processor slots, and SVC replay guards.
- ExitThread removes that thread's SVC replay guard with its adapter/slot;
  ExitProcess clears all remaining replay guards and execution resources.
- Invalid service results and backend rejections fail closed; they are not
  interpreted as yields and are not automatically requeued.
- Blocked, exited, and faulted thread states remain distinct scheduler outcomes.

## Validation

The host-native scheduler regression covers FIFO selection, duplicate and
unknown admission, zero-budget non-mutation, budget/SVC #0 yields, nonzero SVC
handoff, synchronous handled-service requeue, repeated scheduling after a
handled service, ExitThread retirement, ExitProcess queue cancellation,
unsupported-SVC process fault, invalid service rejection, backend rejection,
and stale terminated entries.

The Android ARM64 SVC robustness diagnostic now uses
`GuestRoundRobinScheduler<GuestProcessExecutor>` for 128 ExitThread cycles,
a handled-service requeue followed by ExitThread, whole-process ExitProcess,
and unknown-SVC rejection. It checks the post-service thread/process states,
queue emptiness, duplicate-dispatch protection, and JIT/processor-slot cleanup.

## Explicit limitations

This is still a **single-host-thread cooperative scheduler**, not Horizon's
`KScheduler`. It does not add Horizon priority policy, affinity, preemption,
timer/reschedule interrupts, wait queues, timeout semantics, priority
inheritance, per-core scheduling, or parallel guest execution. The only real
core services remain the source-verified terminal ExitThread and ExitProcess
mappings; the additional handled SVC is a controlled diagnostic fixture.

This phase does not establish a complete Horizon kernel, real guest workload
compatibility, NVN translation, or commercial Switch title execution. Do not
label the scheduler as a full Horizon scheduler.
