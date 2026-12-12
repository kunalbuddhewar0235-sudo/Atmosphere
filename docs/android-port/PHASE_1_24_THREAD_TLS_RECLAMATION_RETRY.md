# Phase 1.24 — retryable thread TLS reclamation

## Bug found

`GuestProcessExecutor::reapExitedThread()` previously discarded the session record even when `retireThreadResources()` could not confirm release of the thread's TLS region. The TLS address remained in the executor's per-thread resource map, but the `Exited` record—the normal scheduler/reaper retry point—was removed. A later transient recovery therefore could not complete normal thread reclamation without a process reset.

The helper also returned no status, making this failed-release condition invisible to callers.

## Correction

- `retireThreadResources()` now returns whether the TLS region was successfully released.
- The JIT adapter, exclusive state and processor slot are still retired for an already-`Exited` thread; they are not needed for further execution.
- The TLS mapping remains indexed when release fails.
- `reapExitedThread()` retains the `Exited` session record and returns failure until TLS release succeeds. `GuestRoundRobinScheduler` keeps failed reaps in a dedicated retry queue, attempts a bounded snapshot once per scheduler turn, and continues scheduling unrelated Ready threads. It reports `ThreadReapPending` rather than misclassifying a transient release failure as an invariant failure.
- Unstarted-thread discard paths now require resource retirement to succeed before removing the session record.
- Explicit termination still commits the exited/waitable state, while the normal reap call provides the retry boundary for resource release.

## Regression

`testExitedThreadReapRetriesFailedTlsRelease()` injects two consecutive TLS-release failures: one during termination cleanup and one during the first scheduler reap. It verifies that the scheduler retains a pending reap, the `Exited` record survives, adapters and processor slots are retired, and the next scheduler turn retries successfully, releases the TLS slot and removes the record. The test also checks stale TLS access is rejected and the signaled thread handle can be closed.

## Scope

This is host-runtime resource-lifetime hardening. It does not model Horizon kernel thread objects, scheduler behavior, or page-table semantics.
