# Peanut Atmosphere run handoff — 2026-12-21

## Verified baseline

- Target branch: `android/accelerated-integration-staging`; never use `master`.
- Phase 3.55 PR #348 merged at `3fc8141a321635d66b802a629983a70dd5baf95a`.
- PR: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/348
- Post-merge staging workflow #3683 / run 50778297597 completed successfully.
- All three jobs passed: Rust guest runtime validation (including host static library, shader-tool tests, Android ARM64 core and NativeActivity builds), complete ARM64 debug APK assembly and in-APK NativeActivity/manifest verification, and migration readiness.
- The earlier PR #347 / Phase 3.54 merged at `4c7c39728a3021682bc2f70f647bd112615e8aeb`.
- PR #348 keeps the four SM50-reference FADD patterns disabled for the SwitchGm20b profile. Unknown or unsupported profiles fail closed.

## Current phase

Phase 3.56 — public Maxwell/Switch ISA evidence register and golden-vector acceptance gate.

## Changes in this phase

- Add `docs/PEANUT_SHADER_ISA_EVIDENCE.md` to distinguish Switch-specific architecture evidence, Maxwell SM50 encoding provenance, and secondary implementation notes.
- Explicitly document that the existing unmasked-bit test is a mask robustness test, not proof of operand/modifier semantics.
- Keep SwitchGm20b disabled until provenance-tagged golden vectors and independently corroborated semantics exist.

## Open PR and CI

- Feature branch: `rust/phase-3.56-gm20b-isa-evidence-guard`.
- Base: `android/accelerated-integration-staging` at `3fc8141a321635d66b802a629983a70dd5baf95a`.
- PR and exact-head CI: to be opened/run after the evidence register is committed.

## Blockers and limits

- No authoritative Switch GM20B FADD raw-word golden-vector corpus has been verified in this run.
- The complete final report for Deep Research session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` was not verifiably available.
- No real Switch game shader compatibility, Vulkan execution, Nothing Phone 3a device test, or native-resolution/native-FPS performance claim is made.

## Next phase

Create and review provenance-tagged Switch GM20B golden vectors for one small instruction family. Keep the decoder fail-closed until raw encoding, operand fields, predication, modifiers, condition-code effects and floating-point semantics have adequate independent evidence. Then add Rust semantic decoding and deterministic tests in a separate focused PR.


## Latest implementation checkpoint — Phase 2.81 (open PR)

- Staging base: `38a96cfc7a27ea1b48ddc2835c23dedcda352fb5` (2026-12-21).
- PR #359: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/359
- Feature branch: `rust/phase-2.81-rust-owned-static-elf-plan`; verified pre-documentation head: `a2d36ff63c9d0ccd68f17f3ee6e04eff3b71ee16`.
- Rust now owns static ELF64/AArch64 ET_EXEC validation and produces a versioned, capacity-bounded PT_LOAD/stack plan through a C ABI. The existing C++ adapter only materializes the validated plan into its current Dynarmic guest address space, preserving W^X permissions and rollback.
- Added deterministic Rust FFI regressions for valid descriptors, output atomicity, invalid image/null input and over-capacity requests. The C/C++ layout has compile-time size assertions.
- Exact-head PR workflow run `50847717491` and push run `50847700696` both completed successfully on `a2d36ff63c9d0ccd68f17f3ee6e04eff3b71ee16`. The PR workflow passed all three jobs: 871 Rust core tests (0 failures), 4 shader-tool tests, host Rust static-library build, Android ARM64 Rust core cross-build, Rust NativeActivity ARM64 build/symbol checks, complete ARM64 debug APK assembly, and in-APK NativeActivity library/manifest verification. The Rust migration readiness report also passed. Earlier runs on intermediate commits were cancelled by newer commits and are not failures of the final head.
- Last verified staging CI before this PR: run #50838062874 passed all three jobs, including Rust core validation, ARM64 debug APK assembly/packaging and migration-readiness. PR artifact `peanuts-atmosphere-debug-apk-arm64` (artifact ID `17459525406`) was uploaded from run `50847717491`, expires `2026-12-28T16:42:08Z`; APK packaging is verified, but no physical A059 execution test is implied.
- No NRO/NSO title launch, Horizon process boot, game compatibility, or Nothing Phone 3a runtime/performance result is established by Phase 2.81.

## Next dependency-ordered work

- After Phase 2.81 merges and staging CI passes, connect the existing authenticated NSO/title loader to the Rust guest-process coordinator and real process-owned address space, using legal fixtures and user-supplied content only.
- Then progress to guest entry execution and required Horizon startup services; keep the Maxwell GM20B decoder profile disabled until the separate Phase 3.56 provenance/golden-vector gate is satisfied.
- Keep Vulkan frame submission and presentation as a distinct milestone after the currently merged Rust instance/device/swapchain ownership. No GPU title rendering is established yet.


## Automation handoff update — 2026-12-21 23:00 IST

- Verified PR #359 is merged (2026-12-21 16:54:44Z). Its Rust-owned static ELF planning migration is now part of staging.
- PR #359 merge base/updated staging checkpoint: `043217dfd063d158e025e46a2167534a787ed3a8`. Staging push workflow run #50851506407 completed successfully.
- Current active phase: Android diagnostics reliability and one-console device test workflow (PR #360).
- PR #360 head: `ae32d7a07eec9203196bd46a4f48cac0b1285603`; base: `android/accelerated-integration-staging` at `043217dfd063d158e025e46a2167534a787ed3a8`; 10 commits ahead, 0 behind at inspection.
- PR #360 narrows the visible test UI to Select Test Inputs, Run All Automated Tests and Export Results JSON, with cancellation only while running. It preserves the precise JNI linker failure and adds APK/ELF/JNI export verification. Its test sequence includes package inspection, optional user-owned keys/CNMT verification and optional homebrew static ELF checks. Live SurfaceView/presentation and destructive Activity/process interruption checks remain manual.
- PR #360 workflow run #50858422323 was queued; at the last inspection APK assembly/packaging was in progress and Rust core validation was queued. No pass/fail conclusion is yet available.
- No device smoke test on Nothing Phone 3a is established. The next action is to complete PR #360 CI, inspect any failing logs, fix on its feature branch, then merge only after all required checks pass and verify post-merge staging CI.
- Deep Research session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` final report remains unverified; architecture-dependent shader assumptions remain gated by repository evidence and golden vectors.
