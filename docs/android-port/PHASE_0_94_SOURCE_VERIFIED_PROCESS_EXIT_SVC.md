# Phase 0.94 — Source-verified Horizon process-exit SVC

**Build:** `0.76.14-phase0.94-exitprocess` (version code 91)  
**Baseline:** `f8f67fb354bb9e8d8b8f61122b58eb1a84bc45e8`  
**Scope:** implement one additional no-argument, non-returning SVC whose ABI and kernel behavior are explicitly present in the repository's Atmosphère source tree.

## Source audit

The current source definitions identify:

- `0x07` — `ExitProcess`, return type `void`, no SVC arguments.
- `0x0A` — `ExitThread`, return type `void`, no SVC arguments.

The kernel implementation in `libraries/libmesosphere/source/svc/kern_svc_process.cpp` provides the AArch64 `ExitProcess64()` wrapper. It passes the default exit tag (`-1`) to the common process-exit routine, which calls the current process's `Exit(...)` method and treats return from that call as fatal. The corresponding thread implementation is `ExitThread64()` in `kern_svc_thread.cpp`, which exits the current thread.

Source references:
- [Atmosphère SVC definitions](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp)
- [Atmosphère process SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/svc/kern_svc_process.cpp)
- [Atmosphère thread SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/svc/kern_svc_thread.cpp)

The SVC definition and implementation source were also inspected in this repository's vendored Atmosphère source tree at the Phase 0.94 baseline. No SVC number or register argument was inferred from a name alone.

## Implemented behavior

The verified dispatcher now registers two terminal dispositions:

- `ExitThread (0x0A)` maps to `ThreadExit`, preserving the existing behavior of terminating only the calling guest thread.
- `ExitProcess (0x07)` maps to `ProcessExit`.

The executor only dispatches after `runSlice()` has returned and the saved thread is back in the serialized executor's quiescent `Ready` state. On `ProcessExit`, it:

1. Requests process stop through `GuestProcessSession::requestStop()`.
2. Marks all `Ready` and `Blocked` thread records `Exited`.
3. Requires the session to transition to `Stopped`.
4. Clears each adapter's exclusive-monitor state.
5. Destroys every per-thread Dynarmic JIT adapter.
6. Releases all processor slots while retaining the stopped session records until explicit reset.

A duplicate dispatch after process exit is rejected because the session is no longer `Ready`. The process-exit path does not resume guest execution.

## Validation

Host-native Dynarmic smoke coverage executes a real AArch64 `SVC #0x07` fixture in a process with two guest thread records. It verifies:

- the SVC is decoded as `0x07`;
- the dispatcher returns `ProcessExit`;
- both thread records become `Exited`;
- the process enters `Stopped` with zero live threads;
- all guest adapters and processor slots are released;
- duplicate dispatch and later execution attempts are rejected.

The on-device Phase 0.94 diagnostic extends the existing SVC robustness test: 128 controlled `ExitThread` cycles, one two-thread `ExitProcess` fixture, unknown-SVC rejection, duplicate-dispatch rejection, architectural immediate bounds and register-preservation checks.

## Explicit limitations

This is a bounded mapping into the existing synchronous `GuestProcessSession`; it is not an implementation of the Horizon `KProcess` object or the complete process termination path. The model does not yet retain a Horizon process exit tag, close a kernel handle table, signal other kernel objects, notify services, or reproduce kernel-wide resource-limit accounting. The current executor serializes guest slices and has no concurrent or preemptive Horizon scheduler.

Calls that require scheduling, waiting, handles or guest-memory ABI validation remain unsupported. In particular, this phase does not implement `CreateThread`, `StartThread`, `SleepThread`, `WaitSynchronization`, thread priority/affinity services, or `GetThreadId`. Their semantics must be audited and implemented separately; they must not be treated as successful by default.

A passing Phase 0.94 test validates this one SVC boundary and local cleanup path. It does not establish a complete Horizon kernel, Switch process loader, game compatibility, NVN translation, or guest-native frame cadence.
