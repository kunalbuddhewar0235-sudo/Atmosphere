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

**Integration limitation:** this is a dispatch boundary, not yet a Horizon
kernel implementation. The Dynarmic adapter still reports SVC exits to its
caller; no production SVC handler is registered, and no guest process/session
currently invokes this dispatcher. The synthetic test handler is test-only.
Blocking and thread-exit outcomes require a real scheduler before they can
resume or switch guest threads.
