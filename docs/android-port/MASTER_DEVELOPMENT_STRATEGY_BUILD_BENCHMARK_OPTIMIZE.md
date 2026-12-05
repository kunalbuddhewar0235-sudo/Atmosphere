# Peanuts Atmosphere — Master Development Strategy

**Status:** Adopted development strategy  
**Branch at adoption:** `android/phase-0.57f-android-a64-device-smoke`  
**Baseline commit audited:** `a4546f214868167bf81a803c13098c38f5bd2174`

## 1. Governing development loop

All development follows:

**Build → Benchmark → Analyze → Optimize → Regression test**

A feature is not considered complete merely because it compiles. Each stage must produce observable evidence, and optimization must be justified by measured bottlenecks. Preserve known-good behavior and add regression coverage before changing performance-sensitive paths.

## 2. Product objective

Build a complete Android application and, subsystem by subsystem, a Nintendo Switch compatibility runtime targeting the Nothing Phone 3a (Snapdragon 7s Gen 3 / Adreno 810).

Long-term goals:
- Discover and manage legally obtained game content and metadata.
- Provide a usable landscape launcher, controller input, and session controls.
- Execute guest AArch64 code through a verified CPU backend.
- Implement only evidence-supported Horizon kernel, memory, SVC, and IPC behavior.
- Translate verified Maxwell/NVN graphics behavior through an intermediate representation to Vulkan.
- Measure actual guest simulation, GPU completion, and Android presentation independently.
- Preserve native title resolution and native title frame cadence as compatibility targets. Do not unlock or fabricate guest FPS, use frame generation, or mistake host refresh rate for guest FPS.

These are goals, not claims of current compatibility or performance.

## 3. Baseline repository audit

The baseline is commit `a4546f214868167bf81a803c13098c38f5bd2174`.

### Implemented foundations (scope-limited)

| Area | Verified repository state | Limitation |
|---|---|---|
| Android shell | Landscape launcher activity and host/device diagnostics | Current screen is a diagnostics UI, not a game library/launcher |
| Vulkan | Host device query, offscreen rendering, resource/texture validation and presentation diagnostics | Not yet a complete guest graphics runtime |
| Maxwell | Pushbuffer decoding, method/register state, bounded synthetic command ingestion and draw-state validation | Synthetic/diagnostic inputs; not a full NVN game workload |
| Guest GPU memory | Guest GPU allocation/address-space and buffer validation models | Not a verified complete Tegra MMU implementation |
| AArch64 | Dynarmic adapter, mapped guest address space, saved architectural state and bounded execution tests | Not a Switch process loader or Horizon execution environment |
| Process lifecycle | Session state and a synchronous single-host-thread executor | Not a concurrent Horizon scheduler; block/resume are bookkeeping only |
| Presentation | Host Vulkan presentation telemetry and guest cadence contracts | No authoritative guest frame producer or title cadence source |
| Performance policy | Advisory thermal/memory/timing governor | Cannot optimize guest work until trustworthy guest timings exist |

### Explicitly not implemented / not proven

- Production Horizon kernel and system-call behavior.
- Horizon IPC and required service implementations.
- Switch executable/content loading and process initialization.
- Thread scheduling, synchronization primitives, TLS and complete guest runtime state.
- Complete NVN frontend, graphics IR, and verified Maxwell/NVN-to-Vulkan translation.
- Game audio, controller integration into guest services, save data and title lifecycle.
- Commercial game compatibility or native-FPS performance.

The upstream Atmosphère firmware source tree must not be counted as an implemented Android emulator feature. Android app/runtime integration is assessed separately.

## 4. Required engineering gates

### Gate A — Stable Android application and diagnostics
- App starts reliably on the target phone and reports actionable startup failures.
- Vulkan diagnostics remain isolated from experimental guest execution.
- Build outputs and device smoke tests are reproducible.
- Benchmark reports are exportable and versioned.

### Gate B — Trustworthy benchmark foundation
Record at minimum:
- Host frame interval and actual presentation timestamps, where supported.
- CPU submission time and GPU execution time, with measurement method stated.
- Guest instruction/tick counts and guest simulation duration once real guest execution exists.
- RAM usage, peak allocations, allocation failures and memory pressure.
- Shader compilation/cache activity.
- Android thermal status and throttling indicators.
- Runtime configuration, device/driver/build identifiers and test workload identity.

Every metric must include provenance and validity. Missing samples are **unavailable**, never zero. Synthetic fixture results must be labelled synthetic. Host presentation FPS must never be labelled guest FPS.

### Gate C — Guest CPU and process correctness
- Resolve the executor's unclassified/empty-exit path and ensure every slice ends in a valid, observable state.
- Make invalid/rejected slice requests distinguishable from guest exits.
- Define stop, fault, reset and teardown ownership without use-after-free.
- Add tests for normal budget exhaustion, SVC exits, memory faults, unsupported paths, cancellation boundaries and repeated execution.
- Keep single-threaded limitations explicit until a real scheduler is implemented.
- Link the CPU backend to the Android runtime only after lifecycle, memory, fault and device-smoke gates pass.

### Gate D — Controlled guest executable
Before commercial content:
- Load a controlled, legally obtained AArch64 test executable.
- Verify entry point, stack, mappings, permissions, registers, code-cache invalidation and clean exit.
- Implement SVC behavior only when its semantics are evidenced and tested.
- Validate IPC and service boundaries with controlled tests.

### Gate E — Switch title loading and Horizon services
- Parse supported Switch content formats and safely identify executable sections.
- Implement verified process memory layout, TLS, thread startup and required services.
- Track unsupported title requirements explicitly.
- Do not claim game launch support until a real title reaches a reproducible guest execution milestone.

### Gate F — Graphics translation and title execution
- Establish the NVN frontend and graphics IR.
- Translate verified Maxwell commands/state into Vulkan operations.
- Validate guest GPU virtual-memory mapping and synchronization from documented/reverse-engineered evidence; do not invent page-table formats, page sizes or permission bits.
- Run controlled graphics workloads before a commercial game.
- Connect guest frame lifecycle and cadence only to authoritative guest frame boundaries.

### Gate G — Game benchmark and optimization
For each title/build/configuration, capture repeatable runs and report:
- Guest simulation timing and guest frame cadence, when authoritative.
- CPU/GPU execution timing and bottleneck attribution.
- Host presentation timing separately.
- Resolution, render-target dimensions and scaling behavior.
- RAM/peak memory, shader cache behavior, thermal state and crashes.

Optimize one measured bottleneck at a time, preserve native title cadence/resolution as the target, and rerun the same workload plus regression suite.

## 5. Benchmark protocol

1. Record device, Android build, Vulkan driver, app commit, title/build identity, settings and thermal starting state.
2. Run a warm-up phase separately from measured runs.
3. Capture multiple measured runs under comparable conditions.
4. Report P50/P95/P99, sample count, dropped/missing telemetry and measurement source where applicable.
5. Separate cold shader-cache and warm shader-cache results.
6. Do not compare runs with materially different thermal or background-load conditions without flagging the difference.
7. Keep raw JSON alongside human-readable summaries.
8. Every optimization change must include before/after measurements and regression results.

## 6. Target-device constraints and policy

- Primary device: Nothing Phone 3a, Snapdragon 7s Gen 3, Adreno 810, 8 GB RAM.
- Initial guest memory budget planning ceiling: 4 GB; this is a budget target, not permission to allocate it all at startup. Android and driver memory must remain available.
- Vulkan remains the primary graphics backend.
- No arbitrary 90/120 FPS target. Target the title's verified native cadence.
- Android display refresh is a host presentation condition, not a guest simulation clock.
- Native title resolution is the target where feasible; do not silently downscale to make benchmark numbers look better.
- Thermal safety and stable sustained behavior take priority over short-lived peak scores.

## 7. Immediate next actions

1. Finish and verify CI for baseline commit `a4546f2`; do not mark the full CI set green while any workflow is still running.
2. Fix and test the guest executor's empty/unclassified exit handling and rejected-slice reporting.
3. Audit app startup/exit stability on the target phone; retain a diagnostics-only fallback screen.
4. Define a versioned benchmark JSON schema and export path before adding more tuning knobs.
5. Implement the benchmark lab against existing host Vulkan diagnostics first; label these results as host diagnostics, not game benchmarks.
6. Continue the runtime gates in dependency order; do not skip directly to commercial-game optimization.

## 8. Completion rule

A feature may be labelled:
- **Implemented:** source exists and builds.
- **CI-tested:** automated tests pass.
- **Device-tested:** reproducibly verified on the target Android device.
- **Guest-tested:** exercised by real guest code or a real guest workload.
- **Game-tested:** exercised by a named, legally obtained game build with reproducible evidence.

These labels are not interchangeable. No compatibility, performance, or FPS claim may exceed its evidence.
