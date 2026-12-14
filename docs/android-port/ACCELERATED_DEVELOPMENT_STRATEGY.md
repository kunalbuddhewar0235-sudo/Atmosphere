# Peanuts Atmosphere — Accelerated Development Strategy

**Adopted baseline:** Phase 1.67 synchronization integration
**Strategy branch:** `android/accelerated-development-strategy`
**Target device:** Nothing Phone 3a (Snapdragon 7s Gen 3, Adreno 810, 8 GB RAM)

## Objective

Reach a real, interactive Switch guest workload as early as engineering evidence allows, without lowering correctness standards or claiming compatibility from synthetic tests. The target remains each title's verified native resolution and native frame cadence. Android display refresh is not guest FPS.

## Development rules

1. **Batch related work.** Do not create a new phase for each small edge-case test. Add focused tests to the relevant subsystem regression suite and reserve named phases for a meaningful capability or integration gate.
2. **Build the vertical path early.** Prefer completing a thin, end-to-end guest path (content to process to SVC/service to graphics submission) over polishing isolated models indefinitely.
3. **Parallelize by interface.** CPU/kernel, content/filesystem, GPU/graphics, and Android services may progress on separate branches once their contracts are written. Merge through integration gates; do not allow duplicate ownership of shared interfaces.
4. **Measure before tuning.** Maintain separate host build time, CPU execution, GPU execution, guest cadence, Android presentation, RAM and thermal telemetry. Missing measurements remain unavailable, never zero.
5. **Keep evidence labels strict.** Implemented, CI-tested, device-tested, guest-tested and game-tested are different states. Passing native tests or building an APK is not evidence of commercial game compatibility.

## Workstreams

### A. CPU, process and Horizon kernel

- Finish and consolidate the current production executor, thread lifecycle and synchronization regression matrix.
- Implement verified SVC ABI behavior, memory effects and error cases.
- Prioritize process startup, TLS, handles, events, mutexes/condition variables and IPC prerequisites.
- Keep unknown SVCs fail-closed; do not invent Horizon semantics.
- Deliver a controlled guest program that performs real IPC/service calls before claiming the kernel path is ready.

### B. Content loading and filesystem

- Audit existing parsers and identify the minimum executable path for a legally obtained title.
- Prioritize NCA/ExeFS/NSO loading, title metadata and verified key handling; preserve strict bounds, integrity and error handling.
- Add explicit update/DLC layering only after base-title loading works.
- Do not claim NSP/XCI launch merely because a container header can be parsed.

### C. GPU and graphics

- Finish evidence-backed Tegra GPU virtual-memory and resource ownership contracts.
- Turn Maxwell pushbuffer/register state into a verified guest graphics command path.
- Implement the required NVN frontend and graphics IR, then translate supported work to Vulkan.
- Validate shader, render-target, synchronization and presentation behavior using controlled guest workloads.
- Keep diagnostic triangles and synthetic guest-draw tests labelled synthetic until guest commands drive them.

### D. Android integration

- Stabilize process/session lifecycle, foreground/background behavior and failure reporting.
- Integrate controller/HID and audio through guest-facing services after their contracts are ready.
- Keep launcher/session UX usable while runtime features are incomplete.
- Protect memory and thermal headroom on the 8 GB device; do not reserve the full 4 GB guest planning ceiling at startup.

## Milestones and exit gates

| Milestone | Exit condition |
|---|---|
| 1.67 — Guest wait-any integration | Real guest SVC waits on multiple handles; signaled index is correct; losing waiter links are removed; duplicate completion is impossible; full CI passes. |
| 1.68 — Synchronization consolidation | Wait, signal, cancel, timeout, close, process teardown and waiter fan-out are covered in a compact shared regression matrix with no per-case phase proliferation. |
| 1.69 — Controlled guest service workload | A real guest ELF executes a documented sequence of supported service calls with verified register, memory and error results. |
| 2.00 — Minimum title-loading vertical slice | One supported, legally obtained title executable is extracted/loaded through the production content and process path; unsupported requirements are reported explicitly. |
| 2.10 — First guest-driven graphics slice | Guest-originated graphics commands traverse the guest GPU memory and Maxwell/NVN translation path into Vulkan and produce a verified frame. |
| 2.20 — First interactive title milestone | A named title reaches an interactive scene with working controls; crashes, missing services and rendering gaps are tracked against repeatable evidence. |
| 3.00 — Sustained compatibility milestone | Repeatable gameplay with stable memory, graphics synchronization, audio/input integration and verified title-native cadence. |

Milestone numbers are planning labels, not a claim that the work is already implemented.

## CI and feedback-time improvements

- Preserve the complete native regression suite, Android unit tests, lint, ARM64 APK build and artifact verification.
- Cache C/C++ compiler outputs with ccache, including the pinned Dynarmic smoke build and host-native regression executables.
- Run independent Dynarmic smoke executables concurrently, while retaining their individual test results.
- Keep Gradle dependency/build caching enabled.
- Use focused local/native checks while iterating, but require the full workflow before merging or declaring a milestone complete.
- Do not create a new branch/phase solely to add one more stress-test loop unless it closes a distinct behavior gap.

## Immediate execution sequence

1. Correct the Phase 1.67 scheduler tombstone cleanup assertion and get the full workflow green.
2. Land and validate ccache plus parallel smoke-test execution.
3. Consolidate synchronization tests and close any remaining production behavior gaps as one milestone.
4. Start the content/NSO loading and verified Horizon service workstreams in parallel with the graphics evidence audit.
5. Integrate at the controlled guest service workload gate; do not skip directly to commercial game claims.
6. Prioritize the first real guest-driven Vulkan frame, then the first interactive title.

## Performance and compatibility policy

- Preserve verified title-native resolution and frame cadence; do not force 90/120 FPS or use frame generation.
- Optimize only measured bottlenecks and record before/after results on comparable thermal conditions.
- Maintain a conservative memory budget and respond to Android memory pressure rather than preallocating the 4 GB planning ceiling.
- Device results must identify the app commit, Android build, Vulkan driver, workload/title build, settings, thermal state, sample count and measurement provenance.

## Completion language

Use **implemented** for source present, **CI-tested** for green automated tests, **device-tested** for repeatable target-phone evidence, **guest-tested** for actual guest-originated execution, and **game-tested** for a named title/build with reproducible gameplay evidence. Never substitute one label for another.
