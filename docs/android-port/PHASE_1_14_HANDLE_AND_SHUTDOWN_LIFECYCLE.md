# Phase 1.14 — Handle lifetime and process shutdown

## Scope

This phase hardens the existing cooperative thread/synchronization lifecycle.
It does not add a Horizon scheduler, preemption, priority dispatch, affinity,
parallel guest execution or commercial game compatibility.

## Findings and corrections

1. **Exited callers could submit new waits.** A thread's synchronization
   object intentionally remains in the handle table while guest handles refer
   to it. The runtime previously treated mere presence in its object map as
   proof that the caller was still alive. WaitSynchronization now rejects a
   signaled/exited caller with InvalidState. Cancelling a retained signaled
   thread handle is an idempotent no-op because no active wait remains.
2. **Process terminal cleanup destroyed handles as a side effect of retiring
   CPU execution resources.** The executor previously reset the synchronization
   runtime whenever JIT adapters and processor slots were retired. Terminal
   cleanup now signals all registered thread objects, clears pending waits and
   undelivered completions, and retains still-referenced handles until
   CloseHandle or explicit process reset.
3. **Exclusive-monitor lifetime outlived all guest execution.** Terminal CPU
   cleanup now clears each adapter's exclusive state before releasing the
   process-wide Dynarmic ExclusiveMonitor. Explicit reset remains responsible
   for clearing the synchronization handle table and session-owned address
   space.

## Regression coverage

guest_process_sync_runtime_test.cpp now checks:

- A signaled thread object remains a valid handle, while the exited caller
  cannot submit a new wait or cancellation.
- 4,096 duplicate/close cycles on an exited thread object preserve the source
  handle and invalidate each closed alias without leaking handle-table entries.
- Cancellation followed by thread exit leaves no pending wait and does not
  create a second completion.
- Process shutdown with a blocked waiter, a ready thread and a never-started
  initialized thread clears all waits/completions, signals every retained
  thread object and preserves open handles until they are closed.
- Explicit runtime reset still clears all handles and completion state.

The existing lifecycle stress test continues to cover repeated individual
ExitThread and backend ExplicitStop reclamation. The Android build compiles the
production executor and the full native regression suite; this phase does not
claim a device-side shutdown fault-injection run.

## Verification boundary

Acceptance requires the full Android workflow: Dynarmic A64 host smoke tests,
GLSL/SPIR-V generation, all host-native C++ regressions, Android unit tests,
lint, ARM64 APK build/verification, isolated Dynarmic smoke APK build and
verification, and artifact uploads. A green workflow verifies these bounded
contracts only; it does not establish Horizon kernel equivalence or Switch
game compatibility.
