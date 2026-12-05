# Phase 0.59 — Guest scheduler and frame-producer integration gate

## Decision

**Status: BLOCKED on a real guest execution runtime. No frame-lifecycle or cadence
code is connected to the Android app in this phase.**

The source audit confirms that connecting `GuestFrameLifecycle` or
`GuestFrameCadenceAccumulator` to the Android Vulkan diagnostic loop would
fabricate guest frame events. This phase records the verified integration
boundary and the implementation order required to reach a real producer.

## Verified repository facts

### 1. The A64 adapter is not part of the Android Vulkan runtime

In `app/src/main/cpp/CMakeLists.txt`:

- `peanuts_vulkan` is built from the Vulkan probe, surface, resource,
  Maxwell decoder/state, guest GPU memory, address-space validation, and
  guest-draw bridge sources.
- `peanuts_dynarmic_a64` is a separate static target containing
  `dynarmic_a64_build_probe.cpp`, `dynarmic_a64_adapter.cpp`, and
  `mapped_guest_address_space.cpp`.
- `peanuts_vulkan` does not link `peanuts_dynarmic_a64`.
- The Android target does not compile/link the Mesosphere kernel scheduler.

The Dynarmic A64 execution smoke therefore validates the adapter as an
isolated native component; it does not establish an Android app guest process
or a live CPU execution loop.

### 2. The current CPU adapter exits to its caller at kernel boundaries

`DynarmicA64Adapter::runSlice(guestTickBudget)` runs a bounded JIT slice.
The adapter reports SVC, guest exception, memory fault, unsupported exclusive
access, and budget exhaustion through `ExitRecord`. In particular,
`CallSVC` records a `SupervisorCall` exit; it does not dispatch a Horizon
SVC service. The caller required to interpret these exits as guest kernel
operations is not present in the Android runtime.

A JIT slice budget is guest instruction/tick accounting. It is not a
guest-frame duration, Android refresh interval, or title FPS measurement.

### 3. The current GPU runtime has no frame or submission owner

`GuestDrawRuntime` owns a bounded mapped allocation, guest writes,
pushbuffer processing, buffer snapshots, and reset. It has no frame begin/end
events, guest scheduler, queue-submission API, or completion callback.

`MaxwellGuestCommandProcessor` transactionally decodes the currently
supported mapped B197 pushbuffer subset and emits validated draw candidates.
Its documented boundary excludes pushbuffer chaining, semaphore scheduling,
shader translation, and Vulkan submission. Decoder success is not submission.

The Vulkan diagnostic path exercises a synthetic guest-draw fixture. It is
not a live guest title or a Switch game submission stream.

### 4. Mesosphere scheduler source is not a standalone Android scheduler

The repository contains `KScheduler` source. The inspected implementation
uses a kernel priority queue, scheduler locking, thread state/priority and
affinity updates, per-core scheduling, interrupt-driven rescheduling,
context-switch accounting, and ARM64 scheduler assembly. It calls into kernel
thread/process and interrupt-management objects.

Compiling an isolated scheduler source file would not provide those required
kernel objects, process lifecycle, interrupt/timer infrastructure, context
switch environment, memory manager, or boot path. It must not be treated as a
drop-in host thread scheduler.

## Required implementation order

The following are hard dependencies, not optional telemetry work:

1. **Android ARM64 execution entry point:** build and run the A64 adapter inside
   the Android process, with explicit ownership of guest memory and adapter
   lifetime. Keep the current isolated smoke test as a separate test.
2. **Guest process and thread model:** establish process address-space
   ownership, thread state, lifecycle, and safe context save/restore.
3. **Horizon SVC/kernel boundary:** dispatch SVC exits through implemented
   services and explicit unsupported-service handling. Do not return fake
   success for unimplemented services.
4. **Guest scheduler:** implement or integrate a scheduler only with verified
   Horizon semantics for priorities, affinity, wait/sleep, yield, interrupts,
   and context switching. Mesosphere source is evidence; its kernel cannot be
   embedded by copying only `KScheduler`.
5. **Graphics submission owner:** provide a real guest graphics API/driver
   entry path, command-batch ownership, successful Vulkan queue submission,
   and the exact fence/timeline completion callback for each submission.
6. **Authoritative frame producer:** identify the title/runtime render-frame
   begin/end boundary and guest-owned render profile (extent and rational FPS).
   A CPU slice, pushbuffer parser call, Android surface callback, host benchmark
   frame, or swapchain present is not a substitute.
7. **Only then integrate telemetry and cadence:** associate guest frame IDs
   with one or more real command batches, report GPU completion independently,
   feed the verified guest profile to the cadence accumulator, and preserve
   Android presentation as a separate clock.

## Acceptance gates

Do not mark guest-frame integration complete until all are demonstrated:

- The Android app actually creates and runs a guest process/thread through the
  runtime execution entry point.
- SVC dispatch and thread scheduling have explicit, tested behavior.
- Guest frame begin/end originate from a documented guest runtime boundary.
- One guest frame can own multiple batches; consecutive frames remain distinct.
- A batch is marked submitted only after successful Vulkan queue submission.
- Completion is reported only by the matching submission's real completion
  primitive.
- Guest FPS and render extent remain unchanged when Android refresh or
  swapchain dimensions change.
- Device-side evidence distinguishes guest frame cadence from host display
  cadence; synthetic fixture results are labelled separately.

## Phase 0.59 outcome

No runtime wiring was added because the required producer does not exist in the
current Android app target. This is an intentional correctness stop, not a
successful guest scheduler implementation. The next coding milestone must
address the Android guest execution entry point and kernel/SVC ownership before
attempting to claim native Switch game FPS preservation.
