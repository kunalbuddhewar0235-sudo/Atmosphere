# Phase 1.48 — Cooperative mutex-state reclamation

## Finding

The cooperative synchronization domain reclaimed empty condition queues, but idle mutex records remained in `mutexes_` after their owner unlocked or terminated without waiters. Workloads that repeatedly create one-shot mutex IDs could retain one map node per mutex for the process lifetime.

## Changes

- Reclaim a mutex record after unlock when it has no owner and no waiters.
- Reclaim an owned mutex record after thread termination when no waiter receives ownership.
- Preserve direct FIFO ownership handoff; mutex records remain allocated whenever a waiter is handed ownership.
- Preserve condition-wait behavior: releasing the last owner may erase the idle mutex record, and a later signal or cancellation recreates the mutex state before reacquisition.
- Add a 128-ID churn regression, owner-termination cleanup coverage, and condition wait/signal reacquisition coverage.

## Validation

Require the unified Actions pipeline to pass the complete native C++ regression suite, Android unit tests/lint, ARM64 APK build and isolated smoke APK build.

## Device constraints

This reduces retained map nodes for one-shot synchronization objects. It adds no host threads, polling, or per-frame work and preserves deterministic cooperative scheduling.
