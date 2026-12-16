# Phase 1.74 — prevent cross-thread nested service-session deadlocks

## Bug

The same-thread dispatch-context chain prevents an A → B → A cycle on one thread. It does not by itself prevent a cross-thread inversion: thread 1 owns session A and waits for B while thread 2 owns B and waits for A. Blocking on the nested target session's dispatch mutex can deadlock both threads.

## Fix

Top-level synchronous requests continue to serialize normally. A request nested inside another service dispatch now attempts to acquire its target session's dispatch mutex without blocking. If another thread owns it, the nested request returns SessionBusy instead of waiting in a lock cycle.

## Regression

A two-thread barrier holds both outer sessions inside endpoint dispatch before each thread calls the opposite session. Both nested calls must return SessionBusy, both outer calls must publish their own replies, and both sessions must close cleanly.

This remains transport-neutral dispatch-safety work, not a full HIPC/TIPC or Horizon kernel implementation.
