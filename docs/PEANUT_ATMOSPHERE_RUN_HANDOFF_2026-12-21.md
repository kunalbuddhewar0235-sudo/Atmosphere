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
