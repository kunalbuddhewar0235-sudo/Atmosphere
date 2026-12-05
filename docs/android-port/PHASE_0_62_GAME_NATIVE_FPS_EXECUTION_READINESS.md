# Phase 0.62 — game-based native-FPS execution readiness

## Objective

Move Peanuts Atmosphere toward measuring a real Nintendo Switch title's native
frame cadence. Luigi's Mansion 3 is the first end-to-end validation candidate.
This phase does not claim that the title can currently be launched.

## Verified starting point on android/phase-0.57f-android-a64-device-smoke

The current Android app entry point is a Vulkan diagnostics UI. The native
Android app target builds the Vulkan diagnostic path and GPU/Maxwell helper
code. The Dynarmic AArch64 adapter is built as a separate static target and is
not linked into the app's active runtime execution path.

The existing Dynarmic adapter can execute bounded AArch64 slices against the
guest address-space abstraction. Its SVC callback currently reports an
SupervisorCall exit to its caller. The repository's SVC dispatcher is a
boundary/registry, not a production Horizon service implementation. The
existing A64 smoke sequence is synthetic and does not load a Switch process.

The guest frame lifecycle and telemetry components are caller-driven contracts.
They do not discover frame boundaries, infer cadence from Maxwell pushbuffers,
or create a guest process.

## Scope and non-goals

- Preserve the guest-native-FPS policy from Phase 0.60.
- Preserve native title resolution; do not introduce dynamic resolution,
  frame generation, FPS unlocking, or 90/120 FPS targets.
- Do not use Android display refresh, host submission rate, or synthetic
  Vulkan benchmark frames as a source of guest FPS.
- Do not guess Horizon process metadata, SVC semantics, memory layout,
  page-table formats, or game frame-boundary signals.
- Do not modify the existing FIFO/MAILBOX policy in this phase.
- Do not claim Luigi's Mansion 3 compatibility until a real guest process
  reaches verified execution and rendering milestones.

## Required implementation gates

### Gate A — Android runtime ownership

1. Define an explicit guest session owner and lifecycle: created, loading,
   running, stopping, stopped, and faulted.
2. Define guest process and thread ownership, including address-space lifetime,
   saved A64 state, fault propagation, and clean cancellation.
3. Integrate the Dynarmic adapter into a dedicated native runtime target only
   after its dependencies and Android ABI build are verified.
4. Keep the current diagnostics UI usable and isolate guest-session failures.

### Gate B — controlled guest executable

1. Use a small, legally obtained, controlled AArch64 test executable before
   attempting a commercial title.
2. Load it only through a documented guest image/process format path.
3. Verify entry PC, stack, memory mappings, register state, instruction-cache
   invalidation, and process exit.
4. Add an SVC dispatcher call path, but register only handlers whose ABI,
   arguments, return values, memory effects, and error behavior are supported
   by matching Horizon source evidence.
5. Keep unknown SVCs explicitly unsupported. Do not fake successful service
   responses to push a game farther.

### Gate C — title loading prerequisites

1. Establish the actual Switch content/container parsing and executable
   extraction path for the selected title and version.
2. Establish verified process metadata, code/data mappings, TLS, IPC/service
   dependencies, and thread startup semantics.
3. Keep keys and title content user-supplied; never include copyrighted game
   content or title keys in the repository or CI artifacts.
4. Do not attempt a full game launch until the required loader and service
   dependencies are implemented and testable.

### Gate D — authoritative guest frame instrumentation

1. Identify a real guest frame boundary from verified title/runtime behavior.
   Do not treat arbitrary Maxwell draw calls or command-buffer submissions as
   frame boundaries.
2. Associate each guest frame with its actual guest CPU simulation interval,
   guest command batches, Vulkan submissions, and GPU completion events.
3. Obtain title cadence from authoritative runtime/title evidence. If it is
   unavailable, report cadence as unknown rather than assuming 30 or 60 FPS.
4. Record guest frame intervals independently from Android presentation
   intervals.
5. Prove that host refresh does not accelerate, duplicate, or skip guest
   simulation steps.

## Luigi's Mansion 3 validation sequence

Once Gates A–D are satisfied:

1. Record exact title ID, region, base version, and installed update state.
2. Confirm the title's native render resolution and target cadence from
   authoritative title/runtime evidence; keep unknown fields unknown.
3. Launch to a repeatable, non-menu gameplay scene.
4. Capture a bounded warm-up and measurement interval with guest CPU, GPU,
   completion, and presentation timestamps.
5. Report guest simulation FPS, guest completed-frame FPS, and host displayed
   cadence as separate metrics, with sample counts and missing-data counters.
6. Repeat the same scene and settings to check run-to-run consistency.
7. Report crashes, unsupported services, rendering gaps, memory pressure, and
   thermal state. Do not extrapolate synthetic benchmark results to the title.

## Acceptance criteria

This phase is not complete merely because the APK builds. A real guest test
executable must execute on the Android device, use the verified process/thread
path, and return through the implemented fault/SVC lifecycle without corrupting
state. Game-based native-FPS validation remains blocked until a real title
loads, produces authoritative guest frame boundaries, and reaches actual GPU
completion.

## Current decision

The repository audit confirms that the immediate blocker is guest process and
execution ownership—not Android refresh-rate tuning. Implement and test Gate A
and the controlled executable portion of Gate B before attempting Luigi's
Mansion 3. Keep Phase 0.60's guest-native cadence policy unchanged.
