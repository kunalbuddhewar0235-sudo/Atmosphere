# Phase 1.03 — bounded cooperative guest round-robin scheduler

## Purpose

This phase replaces manual caller-selected thread ordering in the controlled guest-thread fixture with an explicit deterministic FIFO ready queue. It is the next scheduler integration increment on top of the existing per-thread AArch64 contexts and shared process address space.

## Implemented contract

- Only threads whose process-session state is `Ready` may enter the ready queue.
- Duplicate queue entries are rejected.
- One call runs at most one bounded guest slice.
- A `SliceBudgetExhausted` result returns the thread to the tail of the FIFO queue.
- The existing diagnostic `SVC #0` fixture boundary is treated as a cooperative yield and also returns the thread to the tail.
- Every other SVC stops automatic scheduling and is surfaced as a kernel/service boundary. The caller must dispatch verified behavior and explicitly enqueue the thread again only if it remains `Ready`.
- Blocked, exited and faulted threads are not requeued. Stale queue entries are discarded.
- A thread that remains `Running` after the synchronous slice returns is an invariant failure.
- Slice budgets count guest ticks/instructions; Android wall time, display refresh and FPS are not scheduling inputs.

## Validation

The host-native scheduler regression covers FIFO round-robin order, tick-budget yield, diagnostic SVC #0 yield, nonzero-SVC handoff, explicit requeue after a service boundary, duplicate/unknown enqueue rejection, zero-budget non-mutation, stale terminated entries, and terminal fault handling.

The Android controlled three-thread fixture now uses this queue to run writer, independent and reader threads in deterministic order. It verifies per-thread CPU context preservation and a shared-memory write/read round trip while each guest slice runs serially.

## Explicit limitations

This is a **single-host-thread cooperative scheduler scaffold**, not Horizon's `KScheduler`. It does not implement or claim:
- Horizon priority values, priority inheritance or priority queues.
- Core affinity or per-core ready queues.
- Preemptive scheduling, timer interrupts, reschedule interrupts or host parallelism.
- Horizon wait/sleep timeout semantics, synchronization SVC dispatch, handle tables or waitable kernel objects.
- Complete thread startup ABI, TLS allocation/initialization, thread-local region SVCs, or full architectural state beyond the current Dynarmic adapter contract.
- Real guest workload or commercial Switch title compatibility.

The repository's Mesosphere scheduler source remains reference evidence only; it is not linked into the Android runtime. Implementing Horizon scheduling requires verified kernel semantics and the missing interrupt/timer/process infrastructure. Do not label this phase a Horizon scheduler or parallel guest execution pass.
