# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and the historical migration handoff.

## Repository state
- Repository: kunalbuddhewar0235-sudo/Atmosphere
- Integration branch: android/accelerated-integration-staging
- Verified staging HEAD before Phase 3.10: 602c69e71884e9cfa05864b5f184679771efbbea
- Latest merged implementation PR: #297, Phase 3.09 selected EL0 system-register access.
- Merge commit: 602c69e71884e9cfa05864b5f184679771efbbea
- Exact-head push workflow #50631837101 and independent PR workflow #50631841866 passed 504 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Post-merge staging workflow #50632164858 passed 504 Rust tests (0 failed), host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Current feature branch: rust/phase-3.10-rust-horizon-svc-dispatcher, targeting only android/accelerated-integration-staging. Never use master.

## CPU and guest-runtime status
rust/peanuts-graphics-core/src/a64_cpu.rs remains a bounded AArch64 interpreter, not a complete Switch CPU/JIT. It includes selected scalar FP operations, selected AdvSIMD vector integer instructions, and selected EL0 MRS/MSR support.
- Guest memory and ELF/NSO loader foundations are in Rust.
- The existing native C++ SVC dispatcher is a bounded registry, not a complete Horizon implementation. Phase 3.10 migrates its portable registry/context policy into a Rust module.
- The Rust base registry contains only ExitProcess (0x07) and ExitThread (0x0A); synchronization/event/handle SVCs remain unregistered until process-owned runtime and scheduler semantics exist.
- Handler errors use explicit Result rollback; static-library profiles use panic=abort, so the dispatcher does not claim panic recovery.
- The current phase does not yet replace or connect the C++ call-site adapter. That narrow caller/ABI bridge remains future work.

## Package and legality boundary
The repository contains incremental parser/verification and bounded executable-loading paths for lawful homebrew/test fixtures. It is not yet a complete Switch title-loading pipeline. User-supplied keys/content remain external; do not distribute proprietary keys or copyrighted firmware.

## Architecture and target constraints
The desired app is Rust-first/Rust-native, but legacy C++ and Android Java/Kotlin sources remain; full migration is incomplete. Rust static-library Android ARM64 cross-build is not an APK or device execution test.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Constraints: conservative 4 GiB guest-memory ceiling; preserve guest native resolution and native frame cadence; no frame generation or forced FPS unlocking.
- No new device measurements or commercial Switch-game compatibility claims are recorded.

## Current phase and next dependencies
- Phase 3.10 feature branch: rust/phase-3.10-rust-horizon-svc-dispatcher.
- Implementation: Rust SVC registry/context/disposition/rollback model and tests. Exact-head push and independent PR CI pending.
- After merge and staging validation, the next phase should integrate a narrow, stable ABI adapter for the Rust core SVC registry with the existing C++ runtime, followed by process-owned service/session/scheduler state and eventually Horizon IPC.
- Deep Research report session 6b261ef0-ff1c-83ee-8c5e-dd737627f6ca has not been independently verified as available; research-dependent assumptions remain marked.
