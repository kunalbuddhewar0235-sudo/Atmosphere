# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes earlier repository snapshots in this file and the historical handoff log.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.03: `cf22bebb4ed1f96da4e99fa7218619ad9b63530f`
- Latest merged implementation PR: #290, Phase 3.02 AdvSIMD integer AND/ORR/EOR.
- PR #290 merge commit: `cb2c9025e9b17f72549830d5eed7e91971841b02`.
- Exact-head feature push workflow #50626262551 and independent PR workflow #50626331201 passed. Post-merge validation workflow #50626623876 passed 484 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification, and migration-readiness report.
- Staging post-merge validation workflow #50626904054 completed successfully: 484 Rust tests, 0 failures; host and Android ARM64 static-library builds and artifact verification passed.
- Current feature branch: `rust/phase-3.03-advsimd-bic-orn`; target only `android/accelerated-integration-staging`. Never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` is a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent merged slices include selected scalar integer/FP conversions and rounding, numeric FP min/max, AdvSIMD integer vector ADD/SUB, and AdvSIMD integer AND/ORR/EOR.
- Phase 3.03 adds AdvSIMD BIC/ORN only; all unsupported encodings must continue to fail closed.
- Remaining work includes broad AdvSIMD/FP coverage, architecturally correct system-register and exception behavior, MMU integration, execution/performance improvements, and device-level validation.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks, and bounded NSO loading paths. These are incremental parser/runtime components, not proof of a complete retail-title pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.03 feature branch: `rust/phase-3.03-advsimd-bic-orn`.
- Implementation: BIC/ORN three-same vector logical forms with deterministic host regressions; exact-head and PR CI pending.
- After merge, verify post-merge staging CI. Continue with a source-audited next AdvSIMD slice only after that verification. Then prioritize remaining guest CPU/system-state correctness, MMU, executable lifecycle, Horizon SVC/IPC, and Maxwell/NVN-to-Vulkan integration.
- The complete Deep Research report identified by session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Research-dependent assumptions must remain explicitly marked; current instruction behavior is checked against Arm instruction descriptions and local assembler fixtures.
