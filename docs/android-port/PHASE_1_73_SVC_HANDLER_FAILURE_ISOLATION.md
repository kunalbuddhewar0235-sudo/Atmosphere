# Phase 1.73 — guest SVC handler failure isolation

## Finding

GuestSvcDispatcher invoked registered handlers directly with the executor's mutable SVC context. An exception from a handler could unwind through the guest runtime boundary. A handler that modified registers before throwing could also leave a caller-supplied context partially changed.

## Correction

- Dispatch now copies the SVC context to a local candidate before invoking a handler.
- Handler exceptions are caught at the SVC boundary and return the existing fail-closed `Invalid` disposition.
- Only the four recognized control-flow outcomes (`Handled`, `ThreadExit`, `ProcessExit`, and `Blocked`) publish the candidate context.
- `Invalid` and `Unsupported` outcomes leave the caller's context untouched.
- No guest ABI, SVC number, scheduler behavior, or service implementation was invented or changed.

## Regression coverage

The native dispatcher test registers a handler that mutates x0, SP and PSTATE before throwing. It verifies that dispatch returns `Invalid`, does not propagate the exception, and preserves PC, SP, PSTATE and x0-x7. A second handler mutates x0 and returns `Unsupported`; the test verifies that this candidate is also discarded. Existing success, blocked, thread-exit and terminal SVC tests remain in place.

## Device impact

The path adds one fixed-size AArch64 SVC context copy per dispatched SVC. The context contains a fixed register snapshot and no dynamic containers, so no per-call heap allocation is introduced. The copy occurs at the kernel-service boundary, not in the Dynarmic instruction hot path.

## Scope

This is a robustness correction to the current dispatcher model. It does not implement additional Horizon SVCs, HIPC/TIPC, process scheduling fidelity, or commercial game compatibility.
