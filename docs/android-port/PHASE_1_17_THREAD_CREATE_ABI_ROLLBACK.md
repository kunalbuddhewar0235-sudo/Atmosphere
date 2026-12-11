# Phase 1.17 — Guest thread creation ABI, resource limits and rollback

## Audit findings corrected

1. **CreateThread failures were conflated.** The executor returned a boolean,
   causing a full thread-slot quota, a full process handle table, an invalid
   creator thread and an allocation failure to collapse into OutOfResource.
   The executor now returns a typed result. The SVC layer distinguishes
   InvalidState, LimitReached, OutOfHandles and OutOfResource; OutOfHandles
   uses the kernel result encoding 0xD201.
2. **Handle output parameters could retain stale values after failure.**
   Handle-table insert/duplicate, thread registration, event creation and
   event-pair creation now clear their output handles before attempting work.
3. **Thread registration ignored map insertion results and was not fully
   exception-safe.** It now verifies both runtime indexes and removes the
   newly inserted handle/object on either duplicate-index or allocation
   failure. The output handle is published only after both indexes commit.
4. **CreateThread performed a second thread-handle lookup after registration.**
   The executor now returns the handle from the same transaction that registers
   the JIT, processor slot, session record and sync object.
5. **A failed output-pointer write ignored rollback failure.** A completed
   rollback still reports InvalidPointer. If rollback cannot be proven, the
   handler returns Invalid so the production SVC dispatcher faults the process
   instead of continuing with an orphaned initialized child.

## Regression coverage

- Real GuestProcessExecutor fills all 64 processor slots with a parent and
  63 initialized children, verifies the 65th creation returns LimitReached,
  and checks that outputs remain zero and no resources leak.
- Real GuestProcessExecutor fills all 1024 handle slots, verifies CreateThread
  returns OutOfHandles, and confirms no adapter, processor slot or session
  record is allocated.
- SVC integration tests verify OutOfHandles and LimitReached result codes,
  invalid creator state, guest output write failure rollback and fail-closed
  behavior when rollback is deliberately made to fail.
- Sync-runtime tests exercise exhausted insert/register/duplicate outputs and
  the half-full event-pair path where the first handle must be rolled back
  after the second insertion fails.

## Source-grounded boundaries

The vendored Atmosphere reference path is
`libraries/libmesosphere/source/svc/kern_svc_thread.cpp`:
CreateThread validates process core and priority masks, reserves the process
thread-count resource, initializes a KThread, clones live FPU status, registers
the thread, then adds a handle. `KHandleTable::Add` in
`libraries/libmesosphere/source/kern_k_handle_table.cpp` returns
OutOfHandles when the table is full. The AArch64 context initialization path is
`libraries/libmesosphere/source/arch/arm64/kern_k_thread_context.cpp`.

This Android runtime still does **not** implement Horizon process core masks,
priority masks, the source's timed resource reservation, the kernel TLS
allocation/thread-local region, kernel/user context-switch startup, or full
Horizon StartThread scheduling. The 64-slot cap is this runtime's bounded JIT
processor-resource ceiling, not a claim that it equals Horizon's process
thread-count quota. These limitations remain explicit; this phase does not
claim commercial game compatibility.

## Acceptance

Require the complete CI workflow: Dynarmic execution, GLSL/SPIR-V, all native
C++ regressions, Android tests/lint/ARM64 APK, isolated ARM64 CPU smoke APK,
APK verification and both artifact uploads.
