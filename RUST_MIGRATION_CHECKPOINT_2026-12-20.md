# Verified Rust migration checkpoint — 2026-12-20

This checkpoint supersedes older point-in-time snapshots and historical migration handoff content.

## Repository state
- Repository: `kunalbuddhewar0235-sudo/Atmosphere`
- Integration branch: `android/accelerated-integration-staging`
- Current verified staging HEAD: `05b67ee061da30afce4f384466feb2a56cffe585`; Phase 3.17 post-merge staging workflow #50648866033 passed 592 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness.
- PR #302 (Phase 3.13 process/thread session) merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`; exact-head push #50637773052, PR #50637778712 and staging #50641214739 passed.
- PR #303 (Phase 3.14 cooperative scheduler) merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`; push #50642376445, PR #50642380959 and staging #50642592823 passed. 548 Rust tests and host/Android ARM64 static-library validation passed.
- PR #304 (Phase 3.15 typed handle table) merged at `18376193979a920c1588c8b36f3f850d574b4941`; push #50643806877, PR #50643812288 and staging #50644005543 passed. 567 Rust tests and host/Android ARM64 static-library validation passed. ARM64 artifact SHA-256: `07bb4f333e4f06cf2d5d08359273afe972fe5fb384e753a8bcc5df5185fbb169`.
- PR #306 (Phase 3.16 StartThread SVC) merged at `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0`. Corrected exact-head push #50645372292, independent PR #50645377262, and post-merge staging #50645562771 passed. Each reported 574 Rust tests and successful host/Android ARM64 static-library validation. ARM64 SHA-256: `96c3b3973c784d3e601883b62cef2d521b75fab879a94f38f6f8ff2b781d29f5`.
- PR #307 (Phase 3.17 CreateThread preflight/context) merged at `05b67ee061da30afce4f384466feb2a56cffe585`. Exact-head push #50648663171, independent PR #50648665065 and post-merge staging #50648866033 passed; each reported 592 Rust tests and successful host/Android ARM64 static-library validation, artifact verification and migration readiness.
- Phase 3.17 is merged and verified: `rust/phase-3.17-create-thread-svc` added a pure Rust CreateThread preflight/context builder. It does not yet dispatch SVC 0x08 or publish thread resources/handles.
- Automated workflows validate Rust tests and host/Android ARM64 Rust static libraries, not legacy C++ native tests, full Gradle APK/lint or physical-device execution. No performance or compatibility assertions are supported.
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
- Phase 3.09 PR #297 merged at `602c69e71884e9cfa05864b5f184679771efbbea`; post-merge staging workflow #50632164858 passed.
- Phase 3.10 PR #298 merged and post-merge staging CI #50633086759 passed. Rust AArch64 guest context captures ELR_EL1, SPSR_EL1 and ESR_EL1 on SVC exits.
- Phase 3.11 PR #300 merged at `d9dbca4c506f4da7088e069c5d3bc00fd2c01d35`. Rust SVC policy registers ExitProcess (0x07) and ExitThread (0x0A), with transactional context rollback.
- Phase 3.12 PR #301 merged at `d3e4d150a299ce42bfbad71a3636d3a973b48c27`. Rust guest-slice dispatches CPU SVC exits through the verified registry and commits guest context only for handled dispositions.
- Phase 3.13 PR #302 merged at `952efb202a0d79bf942e1ce2303d20d905a64e82`. Rust process session owns guest address space, thread contexts, lifecycle and committed SVC transitions.
- Phase 3.14 PR #303 merged at `012714e1da6c67662360271ccc1d2e4e05b82b08`. Rust cooperative FIFO scheduler with per-thread interpreter/exclusive state, ticketed cancellation and bounded cleanup; 548 tests passed.
- Phase 3.15 PR #304 merged at `18376193979a920c1588c8b36f3f850d574b4941`. Bounded typed handle table and process-session ownership tied to thread incarnation/process generation; 567 tests passed.
- Phase 3.16 PR #306 merged at `65a5d7fa50257596526ed6ef08e1d2a6ed52d6c0`. Process-aware StartThread SVC 0x09 uses typed handles and returns source-verified Success 0, InvalidHandle 0xE401 or InvalidState 0xFA01; child is queued before caller. 574 tests passed.
- Phase 3.17 complete: pure Rust CreateThread policy/preflight and AArch64 context builder. It receives an ABI-supplied ideal-core sentinel, enforces core mask before priority, preserves the 32-bit SVC priority value, validates raw four-byte executable-entry alignment, the complete writable 16-byte initial stack frame, native memory-before-capacity validation order and late output-handle pointer through an injected memory interface, builds x0/x18/FPCR/FPSR/TPIDRRO_EL0 and requires injected secure entropy with 0x200-byte TLS alignment. Eighteen deterministic tests are included. This does **not** yet allocate TLR/processor resources, bind policy to authenticated NPDM metadata, create/register a process thread/handle, dispatch SVC 0x08 or publish output handle.
- Phase 3.18 merged and staging-verified: PR #308 squash commit `4e1c202869680596b907afcfc69db9b05276742c`; post-merge workflow #50649900138 passed 604 Rust tests, host static-library build, Android ARM64 cross-build, artifact verification and migration-readiness. Adds the reusable 64-slot processor pool and retryable TLR ownership registry. ARM64 artifact SHA-256: `1ec0e1d7857386d9ea556e73bca249a6ea944e586d16c0ff32362858e68524f5`.
- Phase 3.19 in progress on `rust/phase-3.19-guest-memory-tlr-provider`: native-layout 4 KiB/eight-slot 0x200-byte TLR allocator is implemented in Rust GuestMemory with top-down collision-safe arena selection, per-slot access validation, zero-on-release/reuse, write-generation invalidation and final-page reclamation. GuestProcessSession implements the retryable TLR provider contract with unique address-space identities and lifecycle generation. Old registry records are only cleared after explicit whole-address-space-destruction confirmation. Eight deterministic GuestMemory/process-session tests have been added. Exact-head CI has not yet been run; no PR, merge or CreateThread service integration is claimed.
- Next: finish and validate Phase 3.19, merge only after exact-head push and independent PR CI pass, and verify post-merge staging; then compose processor/TLR/adapter/typed-handle ownership into a process thread-resource transaction with complete rollback, followed by actual CreateThread SVC 0x08 dispatch and late typed-handle publication.
- After that, process-owned synchronization/wait queues, Horizon IPC, guest MMU/executable loading and GPU/NVN/Vulkan. Preserve Nothing Phone 3a constraints.
- Deep Research report session `6b261ef0-ff1c-83ee-8c5e-dd737627f6ca` is not independently verified as available; research-dependent assumptions remain marked. Native CreateThread contracts are grounded in repository code and tests.
