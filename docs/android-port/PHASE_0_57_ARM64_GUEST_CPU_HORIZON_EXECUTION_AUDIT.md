# Phase 0.57 — ARM64 Guest CPU and Horizon Execution Audit

## Scope and decision

This phase audits the path from Android app startup to a real Switch guest process, including ARM64 execution, Horizon process/thread lifecycle, SVC/exception handling, guest address spaces, and the handoff to Maxwell/NVN graphics.

**Decision: audit only; no runtime code is added in this phase.** The current Android target does not contain a guest CPU executor or a bootable Horizon kernel integration. Adding a scheduler wrapper or synthetic instruction loop would misrepresent the state of the project.

Audited branch: `android/phase-0.51b-verified-vertex-index-state`  
Audited base commit: `cc21ec8808842a067a631e3d66dd0a75eef63c1c`

## Verified current Android path

### Android build boundary

`app/src/main/cpp/CMakeLists.txt` builds the `peanuts_vulkan` shared library from Vulkan probe/render/surface/resource code and Maxwell/GPU-memory translation components. It does not include `libraries/libmesosphere`, an ARM64 guest execution engine, Horizon SVC dispatch, or a guest process loader.

The Android app manifest starts `.MainActivity`. The inspected `MainActivity.kt` collects host-device information and invokes Vulkan diagnostic, offscreen render, resource-validation, and presentation-benchmark entry points. It does not create a Horizon process, load an NSO/NRO executable, schedule guest threads, or enter a guest instruction loop.

### Existing GPU-side guest seam

- `GuestDrawRuntime` owns a bounded guest GPU allocation/address-space mapping and accepts allocation writes and mapped pushbuffer ingestion.
- `MaxwellGuestCommandProcessor` decodes the currently supported mapped Maxwell B197 pushbuffer subset and produces validated draw candidates.
- The command processor explicitly does not implement pushbuffer chaining, semaphore scheduling, shader translation, or GPU submission.
- `vulkan_render.cpp` currently constructs a synthetic guest draw fixture for diagnostics. Its host submit/fence timing is not a guest CPU or guest GPU execution measurement.
- Phase 0.55 lifecycle and Phase 0.53 telemetry are caller-driven primitives. No authoritative guest frame producer is connected.

Therefore, the existing Maxwell path is a downstream integration seam, not evidence that game code is executing.

## What Atmosphère contributes

The repository contains substantive Horizon kernel implementation sources, including:

- ARM64 CPU/system-register, exception-vector/handler, thread-context and userspace-memory-access code under `libraries/libmesosphere/source/arch/arm64`.
- Process, thread, scheduler, memory manager and page-table implementation under `libraries/libmesosphere/source` and `libraries/libmesosphere/include/mesosphere`.
- SVC definitions, generated dispatch tables, handlers and individual service implementations under `libraries/libmesosphere/source/svc`, `libraries/libmesosphere/source/arch/arm64/svc`, and `libraries/libmesosphere/include/mesosphere/svc`.
- `libraries/libmesosphere/Makefile` declares Nintendo NX and QEMU virt A57 build configurations. `libmesosphere.mk` uses Atmosphère common build configuration, architecture-specific flags, assembly sources and libvapours. This is not currently an Android NDK/CMake target.

These are valuable reference and potential reuse sources, but they are not a self-contained Android guest runtime. Mesosphere's scheduler and exception code rely on kernel execution context, interrupt controllers, physical/virtual memory management, architecture assembly, target board definitions, kernel objects, initialization and boot sequencing. The ARM64 exception and SVC entry paths are privileged-kernel mechanisms; compiling selected .cpp files into the Android app would not provide their required EL1 execution environment or trap semantics.

## CPU execution constraint

The Switch guest application ISA is AArch64, and the target Snapdragon CPU is also ARM64-capable. This creates a possible same-ISA execution optimization, but it does **not** by itself make direct execution of a Switch process inside an ordinary Android app correct.

A real design must explicitly solve:

1. Guest address-space isolation and mapping of guest virtual addresses without corrupting Android process mappings.
2. Guest SVC interception and Horizon ABI dispatch. An EL0 SVC in an ordinary Android process enters the Android kernel, not an embedded Horizon kernel.
3. Guest exception delivery, signal/fault recovery, thread register state, TLS, stack layout and context switching.
4. Switch-specific system calls, handles, synchronization objects, IPC, memory permissions, code memory and resource limits.
5. CPU feature compatibility and instruction behavior across the Switch Cortex-A57 target and the Snapdragon host, including unsupported or differently exposed architectural features.
6. Safe interaction with Android scheduling, signals, process lifecycle and memory-pressure handling.

A userspace AArch64 interpreter/dynamic recompiler, a supported virtualization boundary, or another explicit guest execution strategy must own these semantics. No such executor is present in the inspected Android target. Do not assume KVM availability or that EL1 Atmosphère code can run from the app's EL0 context.

## Required integration architecture

The recommended dependency direction is:

`Android app / lifecycle`
→ `guest runtime coordinator`
→ `guest process loader + guest address-space manager`
→ `AArch64 execution backend`
→ `Horizon ABI/SVC and exception compatibility layer`
→ `Horizon services and process/thread model`
→ `NVN/NVDRV guest graphics submission`
→ `existing Maxwell decode/validation`
→ `shader/pipeline translation`
→ `Vulkan backend`

This is a target architecture, not a claim that these components already exist. The guest process/thread and SVC boundary must be established before a guest-generated GPU command stream can be treated as authentic runtime input.

## Recommended implementation sequence

### 0.57A — execution backend decision and dependency proof
- Inventory available CPU execution/translation implementations and their licenses, Android/NDK compatibility, ARM64 host support, required instruction coverage, exception hooks, memory callbacks and threading model.
- Decide whether the first backend is a dynamic recompiler, interpreter, or a verified virtualization option. Benchmark only after functional correctness.
- Establish the guest-to-host SVC and fault boundary with a minimal, non-game test executable.
- Do not claim Horizon compatibility from an AArch64 hello-world test.

### 0.57B — guest address-space and process-loader contract
- Define guest VA ownership, mapping/unmapping, permissions, code/data regions, shared/transfer memory, TLS and process lifetime.
- Keep guest GPU virtual addresses distinct from guest CPU virtual addresses and Android host pointers.
- Enforce the existing 4 GiB game-process budget as a runtime policy with accounting for guest allocations and translation/runtime overhead; do not treat Android's memory-class report as proof that this cap is enforced.

### 0.57C — minimal Horizon ABI and thread lifecycle
- Implement only verified SVCs needed by a controlled test program, with explicit unsupported-service results.
- Connect guest thread creation, start, blocking, wake, termination and exception delivery to the execution backend.
- Do not import Mesosphere scheduler source until its platform dependencies and privilege assumptions are resolved.

### 0.57D — real guest graphics producer
- Connect guest NVN/NVDRV submission and synchronization to the existing Maxwell ingestion seam.
- Preserve frame identity across multiple command batches and distinguish guest CPU submit, guest GPU execution, and Android presentation.
- Only publish guest render dimensions and native cadence when supplied by verified title/runtime metadata or guest execution state.

## Performance and display policy

- Preserve each title's native render dimensions and native frame cadence by default.
- The phone's 120 Hz display capability is a host presentation capability; it must not rewrite a 30/60 FPS guest target to 120 FPS.
- Do not introduce forced frame generation, frame duplication as guest FPS, or automatic dynamic resolution without explicit guest/title support.
- Keep the 4 GiB game-process budget separate from Android OS memory and the app's own runtime/driver overhead. Add hard accounting and graceful allocation failure before claiming enforcement.
- Measure guest CPU execution and guest GPU execution separately from host submit-to-fence and present intervals.

## Exit criteria for this audit

- Current Android app path and CMake target inspected.
- Atmosphère ARM64, scheduler, process/thread, memory and SVC source families identified.
- Privilege/build-system mismatch documented.
- No placeholder executor or disconnected scheduler wrapper introduced.
- Next implementation step constrained to backend/dependency evaluation, not a fabricated game-launch path.

## Explicit non-claims

This audit does not implement or demonstrate:
- AArch64 guest instruction execution or dynamic recompilation.
- Horizon boot, process loading, scheduler operation, SVC dispatch or exception delivery in Android.
- NSO/ NRO / NSP / XCI game launching.
- NVN/NVDRV guest submission or end-to-end game rendering.
- Enforcement of the 4 GiB guest memory cap.
- Native game FPS/resolution execution.

