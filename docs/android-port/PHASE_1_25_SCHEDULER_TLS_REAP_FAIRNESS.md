# Phase 1.25 — scheduler fairness during retryable TLS reclamation

## Gap found

Phase 1.24 added a pending-reap queue and documents that transient TLS-release failures must not block unrelated Ready guest threads. Its integration regression exercises a retry that eventually succeeds, but the host-native scheduler regression did not expose the scheduler's optional `reapExitedThread()` hook or verify that a still-failing reap allows a peer to execute. The fairness claim therefore lacked a directly executed host-native scheduler test.

## Correction

- Keep the Phase 1.24 scheduler behavior unchanged; code review found the bounded retry snapshot and rotation logic consistent with the intended single-owner scheduling contract.
- Add a dedicated `RetryableReapExecutor` fixture to `guest_process_scheduler_test.cpp`. It can inject transient reap failures while preserving all existing scheduler fixture semantics.
- Add a regression with two guest threads. Thread 801 exits and its first two reaping attempts fail. Thread 802 remains Ready and receives a bounded slice while thread 801 remains pending. The following turn successfully reaps thread 801 while thread 802 continues to execute.
- Assert the pending queue remains present across the failed retry, the exited session record remains available, and the queue drains only after the successful reap.
- The existing Android host-native C++ regression workflow already compiles and runs `guest_process_scheduler_test.cpp`, so this scenario is exercised in CI.

## Validation

The new scenario is part of the `guest_process_scheduler_test` executable run by the repository's Android master pipeline. A passing CI run is required before treating Phase 1.25 as validated.

## Scope

This phase hardens and verifies the host-runtime scheduler's progress guarantees around deferred resource reclamation. It does not implement Horizon kernel scheduling, priorities, preemption, or claim guest-game compatibility.
