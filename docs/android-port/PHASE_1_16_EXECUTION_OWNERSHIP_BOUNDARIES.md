# Phase 1.16 — Execution ownership and SVC handoff boundaries

## Audit findings and fixes

1. **Undispatched SVC could be skipped.** GuestProcessExecutor previously
   accepted another runSlice for a Ready thread immediately after a
   SupervisorCall exit, even when dispatchSvc had not processed that
   boundary. The run path now requires a matching successful dispatch record
   for the exact guest SVC PC before the next guest slice can begin. Rejected
   slice requests do not clear this handoff guard.
2. **Closing the canonical thread handle lost the runtime lookup while
   duplicates remained open.** GuestProcessSyncRuntime now searches the
   process handle table for another live alias and rehomes its internal
   threadId-to-handle index when the original handle closes. The remaining
   alias remains valid for StartThread, cancellation and thread lookup.

## Regression coverage

- The production Dynarmic executor test attempts a second slice after an SVC
  but before dispatch. The second slice must be rejected without modifying
  the saved PC or last SVC record; dispatch then permits normal execution.
- The sync-runtime test duplicates a thread handle, closes the original,
  verifies the alias remains discoverable and usable, terminates the thread,
  observes its wait completion, and closes the surviving alias.

## Scope and limitations

This phase hardens synchronous execution ownership and process-local handle
bookkeeping only. It does not implement a preemptive Horizon scheduler,
parallel guest execution, source-complete CreateThread ABI validation,
hardware timer behavior, full Horizon IPC or commercial game compatibility.

Acceptance requires the complete Android workflow, including Dynarmic A64
host execution, all host-native C++ regressions, Android unit tests/lint,
ARM64 APK verification, isolated CPU smoke APK verification and artifact
uploads.
