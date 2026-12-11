# Phase 1.15 — Process teardown and execution-resource verification

## Scope

This phase validates process-level teardown against the production Dynarmic
executor. It does not add asynchronous host execution, concurrent teardown,
Horizon scheduler equivalence or commercial game compatibility.

## Audit and corrections

- Made GuestProcessExecutor destruction explicitly invoke reset(), ensuring
  adapter exclusive state is cleared and JIT adapters are destroyed before
  their shared exclusive monitor and session-owned guest address space.
- Added a read-only monitor-lifetime diagnostic so integration tests can
  verify that the monitor exists only while a process execution context is
  initialized and is released on terminal cleanup/reset.
- Extended production Dynarmic executor tests to cover terminal guest memory
  faults with a sibling thread and queued synchronization completion, normal
  host-requested stop, and the verified ExitProcess SVC.
- The tests verify that terminal cleanup clears adapters, processor slots,
  replay guards, pending waits and queued completions; thread handles remain
  valid/signaled until CloseHandle; reset clears remaining process state; and
  a faulted executor can be reset and initialized again without old handles.

## Verification boundary

The Dynarmic host smoke target compiles the production GuestProcessExecutor
and DynarmicA64Adapter against the pinned Dynarmic revision. The Android
workflow also runs every native C++ regression, Android unit tests and lint,
ARM64 APK build/verification, and the isolated CPU smoke APK build.

These are host/CI lifecycle checks. They do not constitute concurrent host
teardown support, device-side fault injection, Horizon kernel equivalence,
or Switch game compatibility.
