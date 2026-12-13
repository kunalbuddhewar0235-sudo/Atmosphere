# Phase 1.51 — Constant-time synchronization waiter unlink

## Finding

Wait registrations used per-object vectors. Completing or cancelling one wait erased its thread ID from every registered object's vector, shifting later entries. Cancelling or waking a burst of N waiters on a shared event could therefore perform quadratic queue movement.

## Changes

- Represent each object's FIFO waiter queue as an intrusive doubly-linked queue.
- Store each pending wait's link records in one exactly-sized vector, proportional to its actual object count.
- Retain stable pointers to these records while the pending wait remains in the node-based pending-wait map.
- Remove any object's backlink directly in O(1), without per-object link-node allocations or a fixed 64-entry link array per wait.
- Preserve FIFO notification order and rollback after partial multi-object registration failure.
- Keep all link storage allocation in wait registration, never in notification/completion publication.

## Regression coverage

- Register 128 waiters on one event, cancel every other waiter, and verify the surviving FIFO completion order.
- Verify waiter-link counts and pending-wait counts after cancellation and signal.
- Cancel a wait that is linked to two objects and verify both queues retain their remaining waiters in order.
- Continue to exercise the existing injected partial-registration failure rollback.

## Device constraints

This removes repeated vector shifting from arbitrary waiter cancellation/completion while avoiding per-object link-node allocation. Link storage is sized to the number of waited objects rather than the ABI maximum. It introduces no host threads, timers, or per-frame processing. The runtime remains single-owner and preserves wait-any order.
