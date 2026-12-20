# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD after Phase 3.14: `012714e1da6c67662360271ccc1d2e4e05b82b08`.
- PR #302 (Phase 3.13 Rust guest process/thread session) merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`. Exact-head push workflow #50637773052, independent PR workflow #50637778712 and post-merge staging workflow #50641214739 passed.
- PR #303 (Phase 3.14 Rust cooperative guest scheduler) merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`. Corrected exact-head push workflow #50642376445 and independent PR workflow #50642380959 passed; post-merge staging workflow #50642592823 passed both Rust runtime validation and migration-readiness jobs. The CI suite reported 548 Rust tests passed, host static-library build succeeded, Android ARM64 cross-build and artifact verification succeeded. The verified static-library SHA-256 was `f6e44a46ace7e1f4d9a5234d8f00fb883e9d0529581a1cedfc38e3ef2795a10a`.
- No C++ native regression suite, legacy Gradle APK/lint build or physical-device run was executed as part of Phase 3.14. Do not treat a static-library cross-build as an APK/device validation.
- Current next phase: Rust process-owned typed handle table (Phase 3.15), with CreateThread/StartThread SVC integration intentionally deferred until ownership and ABI behavior are testable. Target only `android/accelerated-integration-staging`; never use `master`.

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
- Phase 3.10 PR #298 is merged and post-merge staging CI #50633086759 passed. The Rust AArch64 guest context captures ELR_EL1, SPSR_EL1 and ESR_EL1 on SVC exits.
- Phase 3.11 PR #300 is merged at `d9dbca4c506f4da7088e069c5d3bc00fd2c01d35`. The Rust SVC policy registers only ExitProcess (0x07) and ExitThread (0x0A), uses typed guest context and rolls back unsupported/invalid/error dispatch changes.
- Phase 3.12 PR #301 is merged at `d3e4d150a299ce42bfbad71a3636d3a973b48c27`. The Rust guest-slice wrapper dispatches actual CPU SVC exits through the Rust registry and copies x0-x7/PC/SP/PSTATE back only for commit dispositions. Five deterministic integration regressions cover handled, terminal, unsupported, error and non-SVC behavior. Exact-head, independent PR and post-merge staging workflows passed.
- Phase 3.13 PR #302 is merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`. The Rust process session owns the guest address space, thread contexts, lifecycle and committed SVC transitions. Thirteen process-session tests cover lifecycle and thread-incarnation behavior. Exact-head push, PR and post-merge staging CI all passed.
- Phase 3.14 PR #303 is merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`. The Rust cooperative scheduler provides bounded FIFO slices, per-thread interpreter/exclusive state, ticketed cancellation with overflow rejection, process-generation and thread-incarnation protection, SVC boundary handling and deterministic terminal/block/requeue rules. Seventeen scheduler regressions plus thirteen process-session regressions were added; the full Rust workspace/core CI reported 548 passing tests and successful host/Android ARM64 static-library builds. Exact-head, independent PR and post-merge staging workflows all passed.
- Phase 3.15 is next: implement a bounded Rust process-owned typed handle table. Follow with StartThread (Phase 3.16) and CreateThread (Phase 3.17), preserving guest memory and resource rollback atomicity. Then process-owned synchronization/wait queues and Horizon sessions/IPC.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available; research-dependent assumptions remain marked. The native source/tests in the repository are the current evidence for handle-table and thread-SVC semantics.
