# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots in this file and the historical migration handoff.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.05: `8b576ea71517b6e6cf9d3a2d3cc748d68b494906`
- Latest merged implementation PR: #292, Phase 3.04 AdvSIMD BSL/BIT/BIF.
- Merge commit: `8b576ea71517b6e6cf9d3a2d3cc748d68b494906`.
- Exact-head feature push workflow #50627776223 and independent PR workflow #50627819697 passed 488 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, archive verification, and migration-readiness.
- Post-merge staging workflow #50628008629 passed 488 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Android ARM64 static-library SHA-256 from the post-merge staging log: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- Current feature branch: `rust/phase-3.05-advsimd-byte-unary`, targeting only `android/accelerated-integration-staging`. Never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` is a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent implemented slices include scalar integer/FP conversion and rounding, numeric scalar FP min/max, AdvSIMD vector ADD/SUB, AND/BIC/ORR/ORN/EOR, BSL/BIT/BIF.
- Phase 3.05 adds byte-wise AdvSIMD NOT and RBIT for Q=0/Q=1 forms. Unsupported encodings remain fail-closed.
- Remaining work includes broad AdvSIMD/FP coverage, architecturally correct system-register/exception behavior, MMU integration, executable and Horizon service lifecycle, Vulkan/Tegra translation, execution/performance improvements and device validation.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks, and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.05 feature branch: `rust/phase-3.05-advsimd-byte-unary`.
- Implementation: byte-wise NOT/RBIT; exact-head push and independent PR workflows pending.
- After merge, verify post-merge staging CI. Continue source-audited CPU/system-state and guest execution work; prioritize MMU, executable lifecycle, Horizon SVC/IPC, and Maxwell/NVN-to-Vulkan integration rather than making compatibility claims based solely on interpreter tests.
- The complete Deep Research report identified by session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Research-dependent assumptions remain marked; current instruction semantics are checked against Arm A64 descriptions and assembler-generated fixtures.
