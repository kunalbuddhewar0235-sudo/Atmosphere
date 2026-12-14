# Phase 1.57 — Scheduler lifecycle invariant audit and mixed stress

## Finding and scope

Phases 1.54–1.56 bounded retry and tombstone work, but did not provide one audit proving that the indexed membership maps and FIFO queues remain structurally synchronized through combined block/wake/cancel/reap sequences.

## Changes

- Add a test-only-use structural report for the ready queue, deferred synchronization-wake queue, and pending-reap deque/set.
- Require every active ready or wake ticket to have exactly one matching FIFO entry; stale ticket tombstones remain legal and are intentionally ignored.
- Require pending-reap deque and ID set to form an exact, duplicate-free bijection.
- Keep audits out of scheduler hot paths. Normal per-turn work remains bounded by the existing retry and stale-entry quotas.

## Regression coverage

- Add a 96-thread mixed lifecycle stress test.
- Block all threads, hand off mutex ownership, force 48 resume failures, and admit the remaining wakes immediately.
- Terminate 12 threads before deferred wakes retry, while forcing reap failures.
- Retry the remaining wakes over multiple bounded scheduler turns while validating all queue invariants.
- Terminate the remaining threads, create a second reap backlog, then drain ready tombstones, stale wake entries, and reaps concurrently.
- Verify no stale thread executes, the scheduler does not report Idle while cleanup is outstanding, and every queue/index is empty and consistent at completion.

## Device constraints

The audit is explicitly called by tests only and does not add O(N) work to the runtime scheduler loop. The stress test exercises the same fixed quotas (8 reaps, 8 wake retries, 16 ready visits, 16 stale wake entries) without changing guest FPS, thread priorities, affinity, or memory budgets.
