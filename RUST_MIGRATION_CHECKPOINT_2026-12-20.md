# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Verified staging HEAD after Phase 3.16 merge: `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0`.
- PR #302 (Phase 3.13 process/thread session) merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`; exact-head push #50637773052, PR #50637778712 and staging #50641214739 passed.
- PR #303 (Phase 3.14 cooperative scheduler) merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`; push #50642376445, PR #50642380959 and staging #50642592823 passed. 548 Rust tests; host/Android ARM64 static-library build and artifact verification succeeded.
- PR #304 (Phase 3.15 typed handle table) merged at `18376193979a920c1588c8b36f3f850d574b4941`; push #50643806877, PR #50643812288 and staging #50644005543 passed. 567 Rust tests; host/Android ARM64 static-library build and artifact verification succeeded. ARM64 artifact SHA-256: `07bb4f333e4f06cf2d5d08359273afe972fe5fb384e753a8bcc5df5185fbb169`.
- PR #306 (Phase 3.16 StartThread SVC) merged at `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0`. Corrected exact-head push #50645372292, independent PR #50645377262, and post-merge staging #50645562771 passed. Each reported 574 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. ARM64 artifact SHA-256: `96c3b3973c784d3e601883b62cef2d521b75fab879a94f38f6f8ff2b781d29f5`.
- The latest PR branch was `rust/phase-3.16-start-thread-svc-rebased`; earlier PR #305 was superseded/closed and must not be resumed.
- No legacy C++ native regression suite, full Gradle APK/lint build, local Cargo execution or physical-device run was performed for these phases. Automated evidence covers Rust tests and host/Android ARM64 Rust static libraries, not APK/device validation.
- Next phase: Phase 3.17 CreateThread SVC. No dedicated active Phase 3.17 PR was found as of this checkpoint; search open PRs before creating a branch. Target only `android/accelerated-integration-staging`; never use `master`.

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
- Phase 3.16 PR #306 is merged at `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0`. StartThread SVC `0x09` is process-scoped and reachable only through `run_next_slice_with_process_services`. Typed process-owned handles resolve to Initialized thread records, which transition to Ready and are admitted FIFO before the caller is requeued. Guest result codes are Success `0`, InvalidHandle `0xE401`, InvalidState `0xFA01`; generic registry dispatch does not intercept StartThread. CI reported 574 passing Rust tests and successful exact-head, independent PR and post-merge staging workflows, including host and Android ARM64 static-library builds.
- Phase 3.17 is next: CreateThread SVC `0x08` with verified native core/priority rules, guest entry and stack validation, initial context/CFI entropy handling, transactional process-owned thread/handle creation, and delayed output-handle publication with complete rollback. Keep SVC result mappings source-verified and distinguish invalid pointer, invalid core/priority, handle exhaustion and resource exhaustion.
- After CreateThread, migrate process-owned synchronization/wait queues and event semantics, Horizon session/IPC behavior, guest MMU/address-space/executable loading, then Maxwell/NVN-to-Vulkan. Preserve Nothing Phone 3a constraints and make no unmeasured performance claims.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` has not been independently verified as available; research-dependent assumptions remain marked. Thread SVC contracts are grounded in repository native sources and regressions.
