# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and the historical migration handoff.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.08: `165e603c65c2978df9d1b0aa921064e04ae0a2e1`
- Latest merged implementation PR: #295, Phase 3.07 AdvSIMD vector CLZ/CLS.
- Merge commit: `165e603c65c2978df9d1b0aa921064e04ae0a2e1`.
- Corrected exact-head push workflow #50629828213 and independent PR workflow #50629833655 passed 496 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Post-merge staging workflow #50630088124 passed 496 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Android ARM64 static-library SHA-256 from post-merge staging log: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- Current feature branch: `rust/phase-3.08-advsimd-rev`, targeting only `android/accelerated-integration-staging`. Never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` is a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent increments include selected scalar integer/FP conversions and rounding, scalar FP min/max, AdvSIMD integer ADD/SUB, logical operations, byte-wise NOT/RBIT/CNT and vector CLZ/CLS.
- Phase 3.08 adds AdvSIMD REV16/REV32/REV64 byte reversal within 16/32/64-bit containers, with valid Q0/Q1 arrangements and reserved-combination rejection.
- Remaining work includes broad AdvSIMD/FP coverage, architectural system-register/exception behavior, MMU integration, executable and Horizon service lifecycle, Vulkan/Tegra translation, execution/performance improvements and device validation.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks, and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.08 feature branch: `rust/phase-3.08-advsimd-rev`.
- Implementation: REV16/REV32/REV64; exact-head push and independent PR workflows pending.
- After merge, verify staging CI, then shift focus toward architectural system state, MMU and guest-process lifecycle rather than claiming broader instruction support equals commercial-game compatibility.
- The complete Deep Research report identified by session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Research-dependent assumptions remain marked; current instruction semantics are checked against Arm ISA descriptions and assembler-generated fixtures.
