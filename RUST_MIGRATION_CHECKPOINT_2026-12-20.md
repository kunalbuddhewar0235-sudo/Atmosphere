# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD / PR #306 base after Phase 3.15 and handoff updates: `d76cee25b63a20f7b317bf1dbced6933e649aa13`. Staging documentation workflow #50644276615 passed.
- PR #302 (Phase 3.13 process/thread session) merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`; push #50637773052, PR #50637778712 and staging #50641214739 passed.
- PR #303 (Phase 3.14 cooperative scheduler) merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`; push #50642376445, PR #50642380959 and staging #50642592823 passed. 548 Rust tests and host/Android ARM64 static-library validation passed.
- PR #304 (Phase 3.15 typed handle table) merged at `18376193979a920c1588c8b36f3f850d574b4941`; push #50643806877, PR #50643812288 and staging #50644005543 passed. 567 Rust tests and host/Android ARM64 static-library validation passed. ARM64 artifact SHA-256: `07bb4f333e4f06cf2d5d08359273afe972fe5fb384e753a8bcc5df5185fbb169`.
- Phase 3.16 PR #306 is open from `rust/phase-3.16-start-thread-svc-rebased`, based on verified staging `d76cee2`. Latest source head before handoff doc update: `5f0304b4c8d9559ac338fc6fe3cad6d12de3f051`; handoff update commit `a6a4275c613f6457e59afc68f52cf24713b0d2f3`, with checkpoint update following. Earlier PR #305 was closed as superseded; do not resume its branch.
- PR #306 first attempt at head `78ea...` had 569 Rust tests pass and one fixture failure (unbound process ID during process-handle test). The test fixture was corrected by binding the owner before loading; StartThread result-code and dispatch-boundary corrections were also added. Final-head CI must run after all source and documentation updates.
- CI validates Rust tests, host Rust static library and Android ARM64 Rust static library, not legacy C++ native tests, Gradle APK/lint or physical-device execution. Do not describe this as a full emulator APK build or game compatibility test.
- Target only `android/accelerated-integration-staging`; never use `master`.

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
- Phase 3.13 PR #302 is merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`. The Rust process session owns guest address space, thread contexts, lifecycle and committed SVC transitions; thirteen process-session regressions cover lifecycle/incarnation.
- Phase 3.14 PR #303 is merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`. Rust cooperative FIFO scheduling, per-thread interpreter/exclusive state, ticketed cancellation and SVC boundary handling were added. CI reported 548 passing Rust tests with successful host/Android ARM64 static-library builds.
- Phase 3.15 PR #304 is merged at `18376193979a920c1588c8b36f3f850d574b4941`. The bounded typed handle table and process-session ownership use thread incarnations/process generations; 567 Rust tests passed with successful host/Android ARM64 static-library builds.
- Phase 3.16 PR #306 is open. StartThread SVC `0x09` is process-scoped and reached only through `run_next_slice_with_process_services`. A typed thread handle resolving an Initialized thread transitions it to Ready and is admitted into the FIFO before the caller is requeued. Source-verified guest result codes are Success `0`, InvalidHandle `0xE401`, InvalidState `0xFA01`; closed/stale/wrong-type handles return InvalidHandle, while valid non-startable targets return InvalidState. The generic registry-only scheduler path does not intercept StartThread.
- Phase 3.16 tests additionally cover closed handles, wrong-type handles, already-Ready targets, generic-path non-interception, FIFO child admission, and ticket exhaustion rollback followed by process stop. The first CI attempt identified an unbound test process ID; its fixture now binds the process before loading. The final source/doc head still requires fresh exact-head push and independent PR validation.
- Phase 3.17 follows: CreateThread with verified core/priority, guest entry/stack, user-supplied CFI entropy, transactional resource ownership and delayed output-handle publication with rollback; then synchronization/wait queues, IPC, guest MMU/executable pipeline and GPU/NVN/Vulkan.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available. Current thread SVC assumptions are grounded in the repository native handler/executor source and regression tests.
