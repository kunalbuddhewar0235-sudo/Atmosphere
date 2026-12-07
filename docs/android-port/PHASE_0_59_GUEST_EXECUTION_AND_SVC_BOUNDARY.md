# Phase 0.59 — Guest execution and SVC boundary

## Status

Architecture gate completed from the current Android branch source. This is
not a game-execution milestone and does not claim native game FPS.

## Verified Android app boundary

The Android `peanuts_vulkan` target in
`app/src/main/cpp/CMakeLists.txt` compiles the Vulkan diagnostic path,
guest GPU allocation/address-space helpers, Maxwell command decoder and draw
description code. The same target does not compile/link the Mesosphere kernel
scheduler.

The separate `peanuts_dynarmic_a64` static target builds
`dynarmic_a64_adapter.cpp`, `mapped_guest_address_space.cpp`, and the
Dynarmic build probe. It is not linked into `peanuts_vulkan` or the app's
runtime execution path.

## Verified CPU adapter behavior

`DynarmicA64Adapter::runSlice(guestTickBudget)` executes a bounded Dynarmic
slice and returns an `ExitRecord`. Its `CallSVC(swi)` callback currently
returns `ExitKind::SupervisorCall` with the SVC number and guest PC. No SVC
dispatcher is invoked. Guest exceptions, unsupported exclusive accesses,
memory faults, and unsupported instruction paths also exit to the caller.

The current host smoke test executes a small synthetic AArch64 instruction
sequence and validates arithmetic, memory writes, register save/restore,
code-cache invalidation, and selected faults. It does not load a Switch
process or execute Horizon services.

## Verified kernel scheduler boundary

The repository contains Mesosphere `KScheduler` implementation and ARM64
context-switch assembly. The scheduler depends on kernel threads, priority
queues, interrupt management, scheduler locks, process switching, per-core
state, architecture context, and kernel initialization. The source is not a
standalone Android thread scheduler and is not part of the Android app target.

Simply adding `kern_k_scheduler.cpp` to the Android CMake target would not
create a valid Horizon scheduler.

## Correct next implementation sequence

1. Define a guest process/thread ownership model with explicit lifecycle,
   address-space ownership, saved A64 state, and stop/fault states.
2. Add an SVC dispatch interface that receives the SVC number and mutable
   architectural thread context, returns an explicit handled/unsupported
   result, and never treats an unknown SVC as success.
3. Implement only SVCs whose ABI, argument registers, return values, memory
   effects, and error behavior are verified from the matching Horizon source.
   Keep unimplemented calls explicitly unsupported.
4. Add guest thread scheduling only after the process/thread model and
   blocking/wakeup semantics exist. Do not substitute Android refresh callbacks
   or host thread scheduling for Horizon scheduling semantics.
5. Load a legally obtained, controlled guest test executable into a verified
   guest address space and exercise process entry, SVC return, thread state
   save/restore, and fault delivery.
6. Connect the real guest render lifecycle to `GuestFrameLifecycle` only
   after a guest graphics/runtime owner emits authoritative frame begin/end
   events and the Vulkan submission owner can associate actual submissions
   and completion primitives with those frames.
7. Feed completed guest frames into cadence/presentation policy. Keep the
   guest target rate independent of Android's display refresh rate.

## Native-FPS acceptance criteria

A native-FPS claim requires all of the following on the Android device:

- A real guest process is loaded and executes beyond the synthetic CPU smoke.
- Guest render profile/FPS comes from verified guest or title runtime state,
  not from Android refresh or a manually selected benchmark setting.
- Multiple actual guest command batches are associated with the correct
  guest frame.
- Submission and completion events refer to the actual Vulkan queue work.
- Guest simulation/render cadence is not accelerated to match 90/120 Hz.
- Measured guest completed-frame cadence is reported separately from host
  display presentation cadence.
- Thermal throttling, missed deadlines, and unsupported title behavior are
  reported honestly.

Until these conditions pass, the 120 Hz Android display is only a host display
capability. It is not evidence that a Switch game is running at 120 FPS.

## Phase outcome

This audit identifies the next executable subsystem: a verified guest process
and SVC dispatch boundary. It deliberately does not wire the isolated CPU
adapter or synthetic Vulkan diagnostic into the production app, because doing
so would imply runtime semantics that are not present.

## Phase 0.59A — SVC dispatch boundary implementation

The Android-side C++ tree now contains
`app/src/main/cpp/guest_svc_dispatcher.h`. It provides:

- A saved SVC context carrying PC, SP, PSTATE, and x0-x7.
- An explicit handler registry keyed by the SVC number.
- Registration requires a non-empty evidence label and a callable handler.
- Unknown SVC numbers return `Unsupported`; they are never treated as success.
- Duplicate registrations are rejected.
- Handler outcomes distinguish synchronous handling, thread exit, blocking,
  unsupported calls, and invalid input.
- `makeGuestSvcContext` accepts only a real `SupervisorCall` exit whose PC
  matches the saved A64 state.

The standalone host test
`app/src/test/cpp/guest_svc_dispatcher_test.cpp` covers unknown calls,
evidence-gated registration, duplicate rejection, register argument/result
mutation, blocked/thread-exit dispositions, and conversion of a matching SVC
exit into a saved context. Both Android CI workflows compile and execute this
test.

**Integration status after Phase 0.80:** the production
`GuestProcessExecutor` now installs one source-verified core service:
`ExitThread` (SVC immediate `0x0A`). Atmosphere's
`svc_definition_macro.hpp` identifies the SVC number and
`libmesosphere/source/svc/kern_svc_thread.cpp` defines the AArch64
`ExitThread64` implementation. The Android executor maps this non-returning
service to termination of the current guest thread and releases its JIT
adapter/processor slot. The on-device ELF integration fixture now emits
SVC `0x0A`, not the earlier synthetic SVC `#0`.

The dispatcher rejects values outside the AArch64 16-bit SVC immediate range.
Unknown in-range SVCs remain unsupported and are faulted rather than reported
as successful. This is one verified service bridge, not a Horizon kernel:
there is no complete handle table, priority scheduler, wait/wakeup path, IPC,
process-management ABI, or kernel exception model. In particular, blocking
services remain unavailable until scheduler semantics are implemented.


## Phase 0.80 — Verified ExitThread bridge

The first production SVC handler is intentionally narrow. It is registered
automatically when a guest process executor is created, using the source
evidence above. The controlled ELF integration test checks that Dynarmic
returns SVC 0x0A, the executor dispatches it, the current guest thread exits,
and the process reaches a clean stopped state. This validates the bridge and
local thread-resource cleanup only; it does not prove the complete Horizon
kernel semantics of thread exit or commercial executable compatibility.


## Phase 0.81 — SVC dispatcher robustness

The Android diagnostic adds a bounded device-side robustness test around the
existing one-service registry; it does not add another Horizon service. The
production executor repeatedly executes a controlled static AArch64 fixture
that invokes ExitThread, sequentially reusing the 64-entry Dynarmic processor
slot pool for 128 guest thread lifecycles. Each cycle checks the SVC number,
saved guest result/PC, thread-exited state, zero live-thread count, and
rejection of a second dispatch for the same exited thread.

A separate controlled fixture invokes an unregistered in-range SVC. The
executor must return Unsupported and preserve a terminal faulted thread state;
it must not resume the guest or report success. Dispatcher tests also cover
out-of-range immediate rejection and preservation of x0-x7/PC/SP/PSTATE for
unsupported or invalid calls. A synthetic handler checks register plumbing;
it is not evidence for any additional Horizon ABI.

The device test is lifecycle and dispatch-boundary validation only. It does
not test concurrent guest execution, concurrent device teardown, full
Horizon error delivery, or commercial title compatibility.
