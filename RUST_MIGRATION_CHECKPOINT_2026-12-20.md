# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.09: `421b62bfa1dd89987743d27544e13c2fd4799492`
- Latest merged implementation PR: #296, Phase 3.08 AdvSIMD REV16/REV32/REV64.
- Merge commit: `421b62bfa1dd89987743d27544e13c2fd4799492`.
- Exact-head push workflow #50630525836 and independent PR workflow #50630578363 passed 499 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Post-merge staging workflow #50630783375 passed 499 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Existing Phase 3.09 PR: #297, branch `rust/phase-3.09-tpidr-el0-registers`, based on the staging HEAD above. Extend this PR; do not open a duplicate phase PR.
- Target only `android/accelerated-integration-staging`; never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` remains a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent increments include selected scalar FP conversion/rounding/min-max/arithmetic operations and AdvSIMD integer arithmetic, logical, byte manipulation, CLZ/CLS and REV16/REV32/REV64.
- Phase 3.09 preserves PR #297's MRS/MSR TPIDR_EL0 and MRS TPIDRRO_EL0 work, and extends it with MRS/MSR NZCV, FPCR and FPSR.
- There is no general exception-level, CPACR or system-access-trap model. Privileged and unsupported system registers remain fail-closed. Supported FP operation helpers continue to reject FPCR settings outside their documented subset.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.09 branch: `rust/phase-3.09-tpidr-el0-registers`; PR #297 is being extended in place with NZCV, FPCR and FPSR support.
- Added work: selected EL0 MRS/MSR for NZCV/FPCR/FPSR; PR #297 existing tests preserve TPIDR_EL0 and TPIDRRO behavior. Exact-head and independent PR CI pending.
- After merge and staging validation, prioritize guest MMU/address-space integration, process/executable lifecycle and Horizon SVC/IPC, then connect CPU/runtime to Maxwell/NVN-to-Vulkan.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available; research-dependent assumptions remain marked.
