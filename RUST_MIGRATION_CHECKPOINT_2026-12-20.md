# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD after Phase 3.10: `0c7e3a2256853f4d141ae2e1b68e642d546e3b64`.
- Latest merged implementation PR: #298, AArch64 SVC syndrome and return-context capture.
- Exact-head push workflow #50632862693, independent PR workflow #50632909273 and post-merge staging workflow #50633086759 all passed Rust validation, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Active feature branch `rust/phase-3.13-process-thread-session`, based on staging HEAD `065c87364eb67fda8795fbd6025250a8444ffe42`; it adds a Rust-owned guest process/thread session and saved AArch64 thread contexts. Exact-head/PR validation is pending. Target only `android/accelerated-integration-staging`; never use `master`.

## CPU implementation status
`rust/peanuts-graphics-core/src/a64_cpu.rs` remains a bounded Rust AArch64 interpreter, not a complete Switch CPU or JIT. Recent increments include selected scalar FP conversion/rounding/min-max/arithmetic operations and AdvSIMD integer arithmetic, logical, byte manipulation, CLZ/CLS and REV16/REV32/REV64.
- Phase 3.09 adds selected EL0 MRS/MSR support for TPIDR_EL0, TPIDRRO_EL0 (read-only), NZCV, FPCR and FPSR; privileged/unmodeled registers remain fail-closed.
- Phase 3.10 records ELR_EL1, SPSR_EL1 and ESR_EL1 for SVC exits while preserving the existing host/HLE CpuExit contract. Vectored EL1 entry, CurrentEL/PSTATE privilege transitions, VBAR_EL1 and ERET are still unimplemented.
- Supported FP operation helpers continue to reject FPCR settings outside their documented subset.

## Package and guest-runtime status
The repository contains legal homebrew/test-fixture support for container metadata, verified NCA/section data, CNMT catalog checks and bounded NSO loading paths. These are incremental parser/runtime components, not a complete title-loading pipeline. User-supplied keys and content remain external; do not distribute keys or copyrighted firmware.

## Architecture and target constraints
The desired application is Rust-first / Rust-native, but legacy C++ and Android Java/Kotlin sources remain in the repository; full migration is incomplete. A Rust static-library cross-build is not an APK build or device execution.
- Target: Nothing Phone 3a A059, Snapdragon 7s Gen 3, Adreno 810, Android 17/API 37, arm64-v8a.
- Design constraints: conservative 4 GiB guest-memory ceiling, preserve guest native resolution and native frame cadence, no frame generation or FPS unlocking.
- No new physical-device measurements or commercial Switch-game compatibility claims are recorded by this checkpoint.

## Current phase and next dependencies
- Phase 3.09 PR #297 is merged at `602c69e71884e9cfa05864b5f184679771efbbea`; post-merge staging workflow #50632164858 passed.
- Phase 3.10 PR #298 is merged and post-merge staging CI #50633086759 passed. The Rust AArch64 guest context now captures ELR_EL1, SPSR_EL1 and ESR_EL1 on SVC exits.
- Phase 3.11 PR #300 is merged at `d9dbca4c506f4da7088e069c5d3bc00fd2c01d35`. The Rust SVC policy registers only ExitProcess (0x07) and ExitThread (0x0A), uses typed guest context and rolls back unsupported/invalid/error dispatch changes. It is not yet wired into the CPU guest execution loop.
- Phase 3.12 PR #301 is merged at `d3e4d150a299ce42bfbad71a3636d3a973b48c27`. The Rust guest-slice wrapper now dispatches actual CPU SVC exits through the Rust registry and copies x0-x7/PC/SP/PSTATE back only for commit dispositions. Five deterministic integration regressions cover handled, terminal, unsupported, error, and non-SVC behavior. All exact-head, independent PR and post-merge staging workflows passed.
- Phase 3.13 adds `guest_process.rs`: a Rust-owned process session/address-space owner, per-thread A64State records, validated priority/core metadata, single execution-owner admission, block/wake/exit/fault/stop transitions, committed SVC disposition handling and guarded memory release. It is lifecycle bookkeeping, not a scheduler or guest execution loop. Eleven deterministic regression tests were added; exact-head/PR CI pending.
- Next: implement Rust cooperative round-robin scheduling, then CreateThread/StartThread with transactional resource handling and process-owned synchronization. Follow with guest MMU/address-space semantics and executable/Horizon lifecycle.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available; research-dependent assumptions remain marked.
