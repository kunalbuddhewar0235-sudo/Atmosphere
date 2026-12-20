# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD after Phase 3.13: `952efb202a0d79bf942e1ce2303d20d905a64e82`.
- PR #302 (Phase 3.13 Rust guest process/thread session) merged on 2026-12-20. Exact-head push workflow #50637773052 and independent PR workflow #50637778712 passed; post-merge staging workflow #50641214739 passed Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- Active Phase 3.14 branch: `rust/phase-3.14-cooperative-scheduler`, based on staging `952efb2`. Latest implementation commit: `071f42d68abc7d3aebbe36b6881fa65e20601ec0`. It adds a bounded Rust FIFO cooperative scheduler, per-thread CPU context ownership, SVC boundary routing, ticket cancellation with overflow rejection, and monotonic thread-incarnation protection. Feature CI is pending; do not merge until exact-head and independent PR validation both pass. Target only `android/accelerated-integration-staging`; never use `master`.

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
- Phase 3.14 is in progress on `rust/phase-3.14-cooperative-scheduler`. The new `guest_scheduler.rs` runs bounded FIFO cooperative slices through the Rust interpreter, maintains per-thread CPU/exclusive state, handles verified SVC outcomes, and invalidates stale queue entries using non-wrapping tickets, process generations and monotonic thread incarnations. Seventeen deterministic scheduler tests cover FIFO, context preservation, stale/tombstone cleanup, thread-ID reuse, SVC handling, lifecycle shutdown and faults. Exact-head and PR CI are pending; no merge is authorized before both pass.
- Next dependencies after Phase 3.14: Rust CreateThread/StartThread SVC and transactional thread resource ownership, process-owned synchronization/wait queues, then Horizon handle/session/IPC and guest MMU/address-space semantics. Preserve narrow, evidence-gated phases and ABI tests.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available; research-dependent assumptions remain marked.
