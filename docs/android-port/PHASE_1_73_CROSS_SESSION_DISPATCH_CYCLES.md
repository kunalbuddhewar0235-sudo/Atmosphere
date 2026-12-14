# Phase 1.73 — cross-session synchronous dispatch-cycle guard

## Scope

Adds a deterministic regression for a nested service dispatch cycle across two guest service sessions. The path is session A → session B → session A. The innermost request must return SessionBusy before attempting to reacquire A's non-recursive dispatch mutex; the B and A outer dispatches must return normally.

## Contracts verified

- A nested request to a different session is permitted.
- A same-session request found anywhere in the current thread's dispatch-context chain is rejected with SessionBusy.
- A rejected nested request does not corrupt the outer reply or prevent either session from closing after dispatch completion.
- No cross-thread serialization rule is changed.

This is still a transport-neutral synchronous dispatch contract. It does not implement HIPC/TIPC parsing, domain objects, descriptor translation, or Horizon IPC ABI semantics.
