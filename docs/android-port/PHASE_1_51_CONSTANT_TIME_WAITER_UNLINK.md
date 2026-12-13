# Phase 1.51 — Constant-time synchronization waiter unlink

## Finding

Wait registrations used per-object vectors. Completing or cancelling one wait erased its thread ID from every registered object's vector, shifting later entries. Cancelling or waking a burst of N waiters on a shared event could therefore perform quadratic queue movement.

## Changes

- Store each object's FIFO waiter queue as a linked list.
- Record the stable list iterator for every successfully registered object backlink in the owning PendingWait.
- Remove a wait's backlinks directly by iterator in O(1) per waited object.
- Preserve FIFO notification order and rollback after partial multi-object registration failure.
- Keep queue-node allocation in the wait-registration path, never in notification/completion publication.

## Regression coverage

- Register 128 waiters on one event, cancel every other waiter, and verify the surviving FIFO completion order.
- Verify waiter-link counts and pending-wait counts after cancellation and signal.
- Cancel a wait that is linked to two objects and verify both queues retain their remaining waiters in order.
- Continue to exercise the existing injected partial-registration failure rollback.

## Device constraints

This removes repeated vector shifting from arbitrary waiter cancellation/completion. It introduces no host threads, timers, or per-frame processing. The runtime remains single-owner and preserves wait-any order.
