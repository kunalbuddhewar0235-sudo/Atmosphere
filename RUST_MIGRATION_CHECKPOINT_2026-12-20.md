# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and the historical migration handoff.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.07: `36fe0fd25e4580d6237260467a7931e2db92015b`
- Latest merged implementation PR: #294, Phase 3.06 AdvSIMD byte-wise CNT population count.
- Merge commit: `36fe0fd25e4580d6237260467a7931e2db92015b`.
- Exact-head feature push workflow #50628822681 and independent PR workflow #50628862552 passed 493 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Post-merge staging workflow #50629075299 passed 493 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Android ARM64 static-library SHA-256 from post-merge staging log: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- Current feature branch: `rust/phase-3.07-advsimd-clz-cls`, targeting only `android/accelerated-integration-staging`. Never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` is a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent increments include scalar integer/FP conversion and rounding, numeric scalar FP min/max, AdvSIMD vector ADD/SUB, AND/BIC/ORR/ORN/EOR, BSL/BIT/BIF, and byte-wise NOT/RBIT/CNT.
- Phase 3.07 adds AdvSIMD vector CLZ/CLS for 8/16/32-bit elements, including Q=0/Q=1 forms and fail-closed rejection of reserved 64-bit lane encodings.
- Remaining work includes broad AdvSIMD/FP coverage, architectural system-register/exception behavior, MMU integration, executable and Horizon service lifecycle, Vulkan/Tegra translation, execution/performance improvements and device validation.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks, and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.07 feature branch: `rust/phase-3.07-advsimd-clz-cls`.
- Implementation: AdvSIMD CLZ/CLS across valid vector element widths; initial push CI caught and fixed an oversized test literal; corrected exact-head push and independent PR CI pending.
- After merge, verify staging CI. Then prioritize additional CPU architectural state and system register behavior, MMU integration, guest executable lifecycle, Horizon SVC/IPC and Maxwell/NVN-to-Vulkan integration. Avoid claiming compatibility based only on interpreter fixtures.
- The complete Deep Research report identified by session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Research-dependent assumptions remain marked; current instruction semantics are checked against Arm A64 descriptions and assembler-generated fixtures.
