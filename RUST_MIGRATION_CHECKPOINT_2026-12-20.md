# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and the historical migration handoff.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD before Phase 3.09: `421b62bfa1dd89987743d27544e13c2fd4799492`
- Latest merged implementation PR: #296, Phase 3.08 AdvSIMD vector REV16/REV32/REV64.
- Merge commit: `421b62bfa1dd89987743d27544e13c2fd4799492`.
- Corrected exact-head push workflow #50629828213 and independent PR workflow #50629833655 passed 496 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Post-merge staging workflow #50630088124 passed 496 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Android ARM64 static-library SHA-256 from post-merge staging log: `818f1da0df107170825841014391eca8f19a531c90728e47b783e85abdf8bd5d`.
- Current feature branch: `rust/phase-3.09-tpidr-el0-registers`, targeting only `android/accelerated-integration-staging`. Never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` is a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent increments include selected scalar integer/FP conversions and rounding, scalar FP min/max, AdvSIMD integer ADD/SUB, logical operations, byte-wise NOT/RBIT/CNT and vector CLZ/CLS.
- Phase 3.08 adds AdvSIMD REV16/REV32/REV64 byte reversal within 16/32/64-bit containers, with valid Q0/Q1 arrangements and reserved-combination rejection.
- Phase 3.09 adds EL0 MRS/MSR access to TPIDR_EL0 and MRS access to TPIDRRO_EL0. Writes to read-only TPIDRRO_EL0 fail closed without advancing PC or mutating state.
- Remaining work includes broad AdvSIMD/FP coverage, architectural system-register/exception behavior, MMU integration, executable and Horizon service lifecycle, Vulkan/Tegra translation, execution/performance improvements and device validation.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks, and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.09 feature branch: `rust/phase-3.09-tpidr-el0-registers`, based on staging HEAD `421b62bfa1dd89987743d27544e13c2fd4799492`.
- Implementation commit: `138976cd10db5dba010ca911fe04abbde7b560ab`. Adds MRS/MSR TPIDR_EL0 and MRS TPIDRRO_EL0 plus deterministic read/write and read-only rejection regressions. Exact-head CI and PR are pending.
- Phase 3.08 PR #296 is merged; staging push workflow #50630783375 and follow-up run #50631236800 both succeeded. Phase 3.09 must pass exact-head Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness before merge; verify post-merge staging CI afterward.
- Next architectural steps after this phase: model EL0-visible system-register policy and exception behavior comprehensively, then integrate CPU memory translation and process lifecycle. Do not claim broad CPU support from these narrow increments.
- The complete Deep Research report identified by session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Research-dependent assumptions remain marked; current instruction semantics are checked against Arm ISA descriptions and assembler-generated fixtures.


## Phase 3.09 — EL0 TPIDR system-register access (in progress)

- Feature branch: `rust/phase-3.09-tpidr-el0-registers`, based on staging HEAD `421b62bfa1dd89987743d27544e13c2fd4799492`.
- Adds MRS/MSR TPIDR_EL0 and MRS TPIDRRO_EL0 in the Rust AArch64 interpreter. TPIDRRO_EL0 writes are explicitly rejected as unsupported at EL0.
- Adds deterministic instruction-execution regressions for TPIDR_EL0 write/read and TPIDRRO_EL0 read, plus transactional rejection of a TPIDRRO_EL0 write.
- Implementation commit: `138976cd10db5dba010ca911fe04abbde7b560ab`. CI has not yet been observed on this exact head; do not merge until the full Rust and Android ARM64 static-library gates pass.
- Scope: two EL0 thread-ID registers only. This is not a complete system-register, exception, privilege, or CPU implementation.
