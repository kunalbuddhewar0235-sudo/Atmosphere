# Phase 1.47 — Cooperative condition-queue reclamation and cancellation stress

## Finding

`CooperativeSyncDomain::signalCondition` removed the final waiter from a condition queue but retained the now-empty `conditions_` map entry. A long-running process that creates and uses many one-shot condition IDs could therefore retain one map node per condition until process reset.

## Changes

- Erase a condition queue immediately after signaling its final waiter.
- Add a small diagnostic count for regression tests so empty queue retention is observable.
- Preserve condition wait semantics: a signaled waiter still must reacquire its associated mutex before becoming runnable.
- Add an eight-waiter test that signals all waiters, terminates selected waiters while they are queued for mutex reacquisition, and verifies FIFO ownership handoff among survivors.
- Add an eight-thread wait-for chain test that rejects a cycle at its final edge, then verifies that terminating an intermediate waiter removes the dependency edge and changes the subsequent request from deadlock to a normal blocked wait.

## Validation

The unified GitHub Actions pipeline must pass the complete native C++ regression suite, Android unit tests/lint, ARM64 APK build and smoke APK build.

## Device constraints

The change reduces retained condition-map allocations. It does not add worker threads, polling, background execution, or device-specific scheduler assumptions. It preserves the project's deterministic single-owner cooperative synchronization model.
