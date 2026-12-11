# Phase 1.12 — Guest thread lifecycle and handle integration

## Source audit

The SVC IDs and AArch64 argument order are taken from Atmosphère's
`libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp`:

| SVC | Name | x-register contract |
|---:|---|---|
| 0x08 | CreateThread | x0 = output handle pointer; x1 = entry function; x2 = argument; x3 = user stack pointer (kernel parameter name: `stack_bottom`); x4 = priority; x5 = core ID |
| 0x09 | StartThread | x0 = thread handle |
| 0x0A | ExitThread | already handled as a terminal thread lifecycle outcome |

Implementation behavior was checked against the pinned Atmosphère source
revision `48d32d17722d8d5785a9e35f4fdaf66df88a06a2`:

- `libraries/libmesosphere/source/svc/kern_svc_thread.cpp`: CreateThread
  validates core and priority arguments, reserves a process thread resource,
  initializes a user thread, registers it and publishes a process handle.
  StartThread resolves a KThread handle and invokes Run. ExitThread terminates
  the current thread and does not return.
- `libraries/libmesosphere/source/kern_k_thread.cpp`: user threads begin in
  ThreadState_Initialized; Run accepts only that state and changes it to
  ThreadState_Runnable. The initial context receives the entry, argument and
  user stack pointer.
- `libraries/libvapours/include/vapours/svc/svc_types_common.hpp`: user
  priorities are 0–63 and IdealCoreUseProcessValue is -2; this source revision
  defines four virtual cores.
- `libraries/libmesosphere/include/mesosphere/svc/kern_svc_results.hpp`:
  InvalidPriority is result description 112; InvalidCoreId 113;
  InvalidHandle 114; InvalidPointer 115; InvalidState 125; OutOfResource 103;
  LimitReached 132.

This evidence is an Atmosphère source audit, not proof of byte-for-byte
Nintendo firmware 23.5.0 equivalence. Process-specific priority/core masks,
kernel resource reservations, TLS allocation, preemption, priority inheritance
and multi-core scheduling are outside this cooperative Android runtime.

## Implemented

- Registered guest SVC 0x08 CreateThread and 0x09 StartThread in the actual
  process executor dispatcher.
- CreateThread validates the output-handle pointer before allocation, checks
  the executable entry point, validates a 16-byte-aligned writable stack top,
  validates the priority range and core ID range, then creates a typed
  process-owned thread handle.
- The new saved A64 context receives the entry PC, a 16-byte-aligned-down
  user stack pointer and the argument in x0. FPCR/FPSR are cloned from the
  creating thread's saved context, matching Atmosphère's
  `KThreadContext::CloneFpuStatus` behavior. The thread is initially
  Initialized and is not scheduler-runnable.
- StartThread resolves the actual supplied handle through the process handle
  table, rejects stale handles, rejects repeat starts with InvalidState and
  changes Initialized -> Ready.
- After a handled SVC, the scheduler discovers newly Ready child records and
  admits them exactly once without queueing the SVC caller twice.
- Creation and output-write failure paths roll back the unpublished record,
  synchronization object, JIT adapter and processor slot.
- Existing ExitThread (0x0A) terminates the running guest record, signals its
  process-owned waitable thread object and retires its JIT adapter/processor
  slot. The thread handle remains valid and signaled until CloseHandle or
  process teardown.

## Bug-audit corrections

1. Process stop previously retired Ready and Blocked threads but could leave
   never-started Initialized children marked live. Stop now retires them.
2. Terminal executor paths previously reset synchronization handles but could
   retain JIT adapters and processor slots. Terminal cleanup now clears
   exclusive state, destroys adapters, releases slots and resets the sync
   runtime after execution has quiesced.
3. Thread termination now preflights session and synchronization-runtime
   ownership before mutating either side, avoiding the identified partial
   transition where a session record could be exited without its sync object.
4. The synchronization runtime now releases a terminated thread's internal
   object when its final guest handle is closed, while retaining it after
   termination as long as another handle can still wait on it. A handle closed
   before termination keeps the internal object only until the thread exits.

## Deliberate limitations

- The scheduler remains deterministic FIFO and single-owner. Priority is
  range-validated and retained as metadata, but it is not a scheduling weight.
- The process ideal-core sentinel (-2) maps to core 0 because the current
  runtime has no process ideal-core or affinity model. IDs 0–3 are accepted,
  but core affinity is not enforced.
- No Horizon TLS region, kernel stack or resource-limit reservation is created.
  Entry points must already be executable mappings and the stack range beneath
  the aligned stack pointer must already be writable. The random x18 CFI value
  installed by Atmosphère's user-mode thread context setup is not reproduced.
- This is not a Horizon kernel scheduler and does not provide preemption,
  priority inheritance, thread suspension, multi-core execution or deferred
  kernel worker destruction.

## Verification

`guest_thread_svc_integration_test.cpp` covers CreateThread argument setup,
output-handle publication, Initialized-before-StartThread behavior, one-shot
StartThread, scheduler admission, invalid output pointers, priority/core
validation and invalid handles. `guest_process_session_test.cpp` covers
process-stop cleanup of never-started children.

The release gate remains the full host-native regression suite, Android unit
tests, lint, ARM64 APK build and isolated Dynarmic A64 smoke APK checks.
Passing CI validates these bounded runtime contracts only; it does not prove
full Horizon ABI coverage or commercial game compatibility.
