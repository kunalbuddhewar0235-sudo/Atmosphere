# Phase 0.57A — AArch64 Execution Backend Evaluation

## Decision

**Select Dynarmic's A64 frontend/JIT as the primary candidate for a controlled Android proof of concept. Do not integrate it into the app yet.**

Use Dynarmic for Switch title EL0/AArch64 instruction execution only. Implement Horizon compatibility in a separate HLE process/thread/SVC layer around the JIT. Dynarmic is not a Horizon kernel and cannot execute Mesosphere at EL1.

Keep Unicorn as a secondary correctness/reference backend for instruction-level differential tests if needed. Do not select it as the production game CPU backend without comparative on-device benchmarks.

This is a backend selection for the next proof-of-concept stage, not a claim that a guest CPU or Horizon runtime has been implemented.

## Candidate comparison

| Criterion | Dynarmic A64 | Unicorn ARM64 |
|---|---|---|
| AArch64 guest | Yes (64-bit v8) | Yes (ARM64 / ARMv8) |
| AArch64 host | Yes | Android is supported; confirm exact arm64-v8a build |
| Android | Explicitly listed as supported | Explicitly listed as confirmed |
| Execution model | ARM dynamic recompilation/JIT | QEMU-derived CPU emulation framework with JIT |
| Guest memory integration | Explicit read/write/code callbacks; optional page-table/fastmem configuration | Memory mapping and hooks; adapter required |
| SVC interception | Dedicated `CallSVC` callback | Interrupt/hook mechanism; adapter required |
| Exception reporting | Dedicated `ExceptionRaised` callback | Exception/interrupt hooks; adapter required |
| Guest timer/ticks | Explicit tick budget and counter callback | Must be provided by surrounding system |
| License in inspected upstream | 0BSD | GPLv2 |
| Main limitation | User-mode only; not a privileged Horizon kernel | CPU engine only; not Horizon services/kernel |
| Project recommendation | Primary PoC candidate | Secondary reference candidate |

## Source-verified Dynarmic evidence

Inspected upstream repository: `azahar-emu/dynarmic`, branch `master`.

- README identifies the project as an ARM dynamic recompiler using JIT, C++20, Android support, 64-bit v8 guest support and AArch64 host support.
- `src/dynarmic/interface/A64/config.h` exposes `UserCallbacks` for instruction fetch, byte/halfword/word/doubleword/128-bit memory reads and writes, exclusive writes, SVC, exceptions, cache operations, instruction barriers and timing.
- The same configuration exposes an optional fast-memory pointer and guest virtual-address page-table integration. These options require careful address-space design; they must not be enabled by default or mapped directly onto arbitrary Android process memory.
- `src/dynarmic/interface/A64/a64.h` exposes a JIT object with Run/Step, register and vector state access, PC/SP/PSTATE, cache invalidation and halt controls.
- Upstream README explicitly states that only user-mode is emulated and no other privilege levels are implemented. This rules it out as a direct replacement for Mesosphere's EL1 kernel.
- Upstream `LICENSE.txt` is 0BSD. Preserve the license and copyright notices when vendoring; verify all bundled dependency licenses independently.

## Android build and dependency impact

Inspected current app:
- `app/build.gradle.kts` sets `arm64-v8a`, Android NDK native build and C++17.
- `app/src/main/cpp/CMakeLists.txt` currently builds only the Vulkan/Maxwell diagnostic library and uses C++17.
- Dynarmic's upstream CMake requires C++20, discovers Boost, fmt, mcl, robin-map and (for AArch64) oaknut, and includes external submodules. It supports selecting frontends through `DYNARMIC_FRONTENDS`; the Android PoC should enable only `A64`.
- The existing Android CI pins NDK 27.2.12479018 and CMake 3.22.1.

Consequences:
1. The app native target must move to C++20 before adding the selected Dynarmic revision.
2. Dependency acquisition must be reproducible and pinned to an immutable commit. Do not fetch an unpinned upstream branch during builds.
3. Build only A64 frontend and disable Dynarmic's own test suite in the app build; run its relevant tests separately in CI where practical.
4. Verify Android arm64-v8a JIT code generation and executable-memory policy under the exact NDK/API/target device configuration.
5. Verify dependency licensing and source notices before vendoring. 0BSD is permissive, but bundled libraries have their own licenses.
6. Do not enable unsafe Dynarmic optimizations for the first correctness baseline.

## Proposed runtime boundary

`Android app lifecycle`
→ `GuestProcessRuntime`
→ `Dynarmic A64 JIT (EL0 guest thread)`
→ `Horizon HLE SVC dispatcher`
→ `Horizon process/thread/memory/synchronization/service models`
→ `NVN/NVDRV HLE submission interface`
→ `existing Maxwell decode/validation`
→ `shader/pipeline translation`
→ `Vulkan backend`

Each guest thread needs its own CPU architectural state and JIT execution context, while shared guest process state owns address-space mappings, handles, code cache invalidation coordination and shared-memory objects. Cross-thread exclusives and synchronization require a process/core-aware exclusive-monitor design; do not use one unrelated monitor per thread.

The JIT's SVC callback is a boundary into an HLE dispatcher, not permission to call Android APIs as if they were Horizon services. Unsupported SVCs must fail explicitly and deterministically.

## Required proof-of-concept gates

### Gate A — build-only
- Pin Dynarmic commit and dependencies.
- Configure Android arm64-v8a with NDK 27.2.12479018, CMake 3.22.1, C++20 and A64-only frontend.
- Build a small native library target independently of the Vulkan library.
- Record binary size and build duration; do not alter existing Vulkan target behavior.

### Gate B — instruction correctness
- Execute deterministic AArch64 instruction fixtures and validate integer, branch, load/store, SIMD, FP, exclusive, barrier and system-register behavior supported by the A64 user-mode model.
- Validate register state, PC, SP, PSTATE and exception callbacks.
- Differentially compare selected fixtures with Unicorn or a trusted architectural reference.
- Do not infer full ISA correctness from a few arithmetic tests.

### Gate C — memory and SVC boundary
- Use a bounded guest-memory abstraction with explicit permission and unmapped-access behavior.
- Test cross-page reads/writes, code invalidation after guest writes, exclusive operations, SVC ID delivery, exception reporting, instruction cache maintenance and bounded execution budgets.
- No raw host pointer exposure until address-space and guard-page safety is proven.

### Gate D — device performance and safety
- Benchmark on the Nothing Phone 3a, not only CI x86_64.
- Compare interpreter/reference and Dynarmic JIT on identical deterministic workloads after warm-up.
- Measure cold JIT, warm JIT, memory callback cost, code-cache size, CPU time, thermal behavior and peak resident memory.
- Exercise bounded code-cache policy and explicit JIT shutdown/release.
- Do not claim game performance from synthetic microbenchmarks.

## Horizon compatibility boundary

The chosen JIT only executes EL0 user-mode AArch64 instructions. It does not:
- boot Horizon or run Mesosphere at EL1;
- emulate privileged exception levels, GIC, timers, MMU control registers or Switch hardware;
- implement process creation, threads, IPC, handles, synchronization or SVC semantics;
- load NSO/NRO/NPDM or resolve Switch module imports;
- implement NVN/NVDRV or submit Maxwell commands.

Those are separate HLE/runtime systems. Atmosphère's Mesosphere sources remain the behavioral/reference source for verified Horizon semantics, not code that can simply be linked into the Android app.

## Memory, resolution and frame-cadence policy

- Retain the 4 GiB game-process budget as a hard target policy, but account for JIT code cache, guest memory, GPU allocations and runtime overhead separately.
- Do not reserve all remaining Android memory for the guest; Android and the app need headroom.
- Preserve native guest resolution and guest frame cadence by default.
- A 120 Hz Android display is not evidence that a title targets 120 FPS.
- Connect guest frame telemetry only to real guest frame boundaries and measured guest CPU/GPU work.

## Status

- Backend candidate evaluated from upstream source.
- Dynarmic A64 selected for PoC.
- Unicorn retained as optional correctness/reference candidate.
- No engine dependency vendored.
- No Android CMake or Gradle configuration changed.
- No guest CPU execution implemented.
- No on-device performance or compatibility result claimed.

Next step: Phase 0.57B / PoC Gate A — pin a reviewed Dynarmic revision and dependency graph, add an isolated A64-only Android native target, and verify an arm64-v8a build without changing the existing Vulkan target.
