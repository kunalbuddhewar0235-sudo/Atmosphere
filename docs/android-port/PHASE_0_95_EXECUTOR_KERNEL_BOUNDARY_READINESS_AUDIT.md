# Phase 0.95 — Guest executor and kernel-boundary readiness audit

**Build:** `0.76.15-phase0.95-executor-audit` (version code 92)  
**Baseline:** `20961f3e7ced5be40fe49fb16b7ba8d1241ab40c`  
**Target context:** Nintendo Switch firmware 23.5.0; Android host implementation remains a bounded diagnostic runtime.  
**Scope:** audit the process/thread executor, wakeup transitions, AArch64 exclusive monitor, cooperative synchronization model, and the source-backed Horizon SVC boundary. This phase does not add a new Horizon SVC or implement a scheduler.

## Executive result

Phase 0.94's two-thread `ExitProcess` fixture passed on-device and in CI. The audit found one actionable lifecycle state bug and several hard blockers that make concurrent guest execution unsafe or premature.

The lifecycle bug is corrected in this phase: a wake operation now changes a blocked thread to `Ready`; `startThread()` alone changes it to `Running`. The existing host regression test now checks that separation.

The project must continue to use serialized guest slices. Do not enable parallel guest cores, add a wait SVC by mapping it to the cooperative model, or treat the current thread records as Horizon kernel objects.

## Finding P0.95-01 — wakeup incorrectly claimed execution ownership

**Severity:** high for any future scheduler/wait integration.

Before this correction, `GuestProcessSession::resumeThread()` changed a blocked record directly to `Running` and changed the process to `Running`. However, `GuestProcessExecutor::runSlice()` accepts a thread only when its record is `Ready`, then calls `startThread()` to claim the running slot. A thread resumed through the public executor wrapper could therefore be marked running without a dispatchable execution path.

**Correction:** `resumeThread()` now performs only the blocked-to-ready transition. The process remains `Ready`. The scheduler/executor must explicitly select the runnable thread through `startThread()` before execution.

**Regression:** `guest_process_session_test.cpp` verifies Blocked → Ready after wake and Ready → Running only after `startThread()`.

This fixes a host lifecycle contract. It does not create a wait queue, wake event, timeout, or scheduler.

## Finding P0.95-02 — exclusive-monitor invalidation and ordinary stores are not one transaction

**Severity:** blocker for parallel guest execution.

In `dynarmic_a64_adapter.cpp`, ordinary 8/16/32/64/128-bit store callbacks clear the shared Dynarmic monitor and then call `GuestAddressSpace::write()`. These are separate operations. Exclusive stores instead use `GuestAddressSpace::compareWrite()`, which is atomic relative to other operations protected by the mapped address-space lock. That lock does not cover the preceding monitor clear.

If two guest adapters execute concurrently, an exclusive load/reservation may interleave between the monitor clear and the ordinary memory write. The current one-host-thread executor prevents this interleaving only by serializing slices; the address-space mutex alone does not prove a correct multi-core reservation protocol.

**Required before parallel execution:**
1. Define one synchronization/linearization contract shared by every ordinary store, exclusive store, and monitor invalidation.
2. Preserve Dynarmic's processor-local reservation semantics and validate reservation-granule behavior against the configured guest architecture.
3. Add deterministic two-adapter interleaving tests for same-address and different-address stores, failed/successful STXR, CLREX, thread exit, and slot reuse.
4. Run concurrency instrumentation/stress tests after the deterministic tests pass.

No parallel-core execution is enabled by this phase.

## Finding P0.95-03 — cooperative synchronization is not Horizon synchronization

The current `CooperativeSyncDomain` is explicitly a deterministic host-side model. It uses numeric mutex/condition IDs, local queues and a host mutex for serialized 32/64-bit operations. It is not a kernel handle table, kernel synchronization object, or scheduler wait primitive.

The vendored Atmosphère path for `WaitSynchronization64` (`kern_svc_synchronization.cpp`) demonstrates additional behavior: validate the handle count; validate/copy the user handle array; resolve each handle through the current process handle table to synchronization objects; acquire/close object references; convert the timeout; and invoke `KSynchronizationObject::Wait`. The kernel wait routine checks termination, already-signaled objects, zero timeout and cancellation; links per-thread waiter nodes; marks the thread cancellable; begins a scheduler-managed wait; and returns the selected index and wait result. Notification and cancellation unlink wait nodes and interact with the scheduler.

Therefore SVC `0x18 WaitSynchronization` and `0x19 CancelSynchronization` remain unsupported. The existing cooperative mutex/condition tests cannot be used as evidence for those SVCs.

## Finding P0.95-04 — CreateThread/StartThread require kernel objects and user ABI setup

The vendored SVC definition lists:
- `0x08 CreateThread`: output handle, function entry, argument, stack bottom, priority, and core ID.
- `0x09 StartThread`: thread handle.
- `0x0A ExitThread`: no arguments.
- `0x0B SleepThread`: signed nanosecond input.
- `0x18 WaitSynchronization`: output index, user pointer to handles, count, and timeout.
- `0x19 CancelSynchronization`: thread handle.
- `0x25 GetThreadId`: output thread ID and thread handle.

The corresponding Atmosphère `CreateThread` path validates core/priority against process constraints, reserves a process thread resource, creates and initializes a `KThread`, clones FPU status, registers the thread, inserts it into the handle table, and writes the resulting handle to its thread-local region. `StartThread` resolves a `KThread` from the handle table and calls `Run()`.

The Android `addThread(id, A64ThreadState)` helper is only a host test fixture: it accepts a caller-provided integer and already-formed register context. It does not validate a guest function pointer/stack, construct the Horizon thread entry ABI/TLS, allocate a kernel object, reserve process resource limits, or create/close a guest handle. Do not expose it as Horizon `CreateThread` or `StartThread`.

## Finding P0.95-05 — time and yield semantics must not be guessed

Atmosphère's `SleepThread64` path distinguishes positive nanosecond sleeps from three special yield values (without core migration, with core migration, and to any thread). Positive timeouts are converted to hardware timer ticks and adjusted; invalid values have a defined no-op path in the inspected implementation.

The current adapter's `GetCNTPCT()` is a monotonically accumulated host-side guest-slice tick counter. It is not yet shown to match Horizon's hardware timer frequency, offset, virtualization, or cross-core behavior. Do not add `SleepThread`, `GetSystemTick`, wait timeouts, or yield SVC behavior by reusing the existing counter without a separate frequency and conversion audit.

## Finding P0.95-06 — ExitProcess target-version boundary remains explicit

The vendored SVC definition labels `0x07` as a no-argument `ExitProcess`. However, the vendored `kern_svc_process.cpp` AArch64 wrapper itself contains a TODO stating that 23.0.0+ changed the actual SVC handler; the current wrapper passes the default `-1` exit tag to the common process-exit routine.

The Phase 0.94 host/device diagnostic proves the project's bounded `0x07` dispatch and local process cleanup mapping. It does not prove that the vendored wrapper completely reflects Nintendo's 23.5.0 process-exit ABI or the complete kernel exit path. Before claiming target-firmware ABI equivalence, inspect the 23.5.0 firmware handler path and reconcile the Atmosphère TODO with that evidence. Retain the Phase 0.94 limitations around handle closure, object signaling, service notification and resource accounting.

## Scheduler gap confirmed

The inspected Atmosphère scheduler is not a simple cooperative round-robin loop. Its source includes per-core scheduler state, priority-queue selection, affinity/pinned-thread handling, scheduler locks, rescheduling and core-migration paths. The synchronization-object wait path enters that scheduler rather than merely toggling an application-level Boolean.

The current Android session tracks saved contexts and enforces at most one `Running` thread in a synchronous host executor. It does not implement Horizon priority queues, preemption, affinity, migration, kernel wait queues, timer wakeups, cancellation races, or per-core scheduling.

## Readiness matrix

| Area | Current status | Gate to advance |
|---|---|---|
| ExitThread / ExitProcess bounded dispatch | CI + device diagnostic pass | Verify target-firmware-specific ExitProcess details before ABI-equivalence claims |
| Thread lifecycle records | Host fixture only; wake transition corrected | Add source-derived create/start/exit state machine and invalid-transition tests |
| Handles / kernel objects | Not implemented | Typed guest handle table, ownership, reference lifetime and close semantics |
| WaitSynchronization / cancellation | Unsupported | User-pointer/handle validation, signaled-state checks, queue linkage, timeout, cancellation and scheduler wakeup |
| Sleep / timer / yield | Unsupported | Timer frequency, tick conversion, special yield values and scheduler behavior |
| Exclusive-monitor concurrency | **Blocking issue** | Atomic store + invalidation contract and deterministic multi-adapter race tests |
| Parallel guest execution | **Disabled** | All scheduler, memory-order, monitor and lifecycle gates above must pass |
| Commercial Switch title execution | Not established | Loader, full Horizon ABI/kernel, guest workload and graphics translation remain separate gates |

## Next safe milestone

Phase 0.96 should focus narrowly on the exclusive-monitor/memory-store transaction: document the Dynarmic monitor API contract, design an address-space transaction that serializes ordinary writes with reservation invalidation, and add deterministic two-adapter tests. Only after that contract is proven should parallel guest execution or scheduler implementation proceed.

## Evidence sources

Vendored Atmosphère source paths in this repository:
- `libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp`
- `libraries/libmesosphere/source/svc/kern_svc_thread.cpp`
- `libraries/libmesosphere/source/svc/kern_svc_process.cpp`
- `libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp`
- `libraries/libmesosphere/source/kern_k_synchronization_object.cpp`
- `libraries/libmesosphere/source/kern_k_scheduler.cpp`

Upstream source references:
- [SVC definitions](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp)
- [Thread SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/svc/kern_svc_thread.cpp)
- [Process SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/svc/kern_svc_process.cpp)
- [Synchronization SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp)
- [Synchronization object wait/notification](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/kern_k_synchronization_object.cpp)
- [Per-core scheduler implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/master/libraries/libmesosphere/source/kern_k_scheduler.cpp)
- [Prior CPU/process audit: Phase 0.75](PHASE_0_75_CPU_PROCESS_AUDIT.md)
- [Prior cooperative synchronization scope: Phase 0.71](PHASE_0_71_COOPERATIVE_SYNCHRONIZATION.md)
