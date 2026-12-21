# Peanut Atmosphere development handoff

Updated: 2026-12-21

## Current phase

Phase 3.37 — coordinator-driven Rust guest execution.

## Integration state

- Target: `android/accelerated-integration-staging` (never use master).
- Phase 3.31 PR #321 merged by squash: `850bf93dac5e540396241393bcf87e2e4240426d`.
- Phase 3.31 PR #322 merged by squash: `8d8ef7fb8b1f452c101cc5897d96feb3114c1934`.
- PR #321: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/321
- PR #322: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/322
- Both PRs targeted staging. Their exact-head push and independent PR workflows completed successfully; Rust guest runtime validation and migration readiness jobs passed on both heads.
- PR #321 head: `5c4afa7c21e6480161bacc0334ac50b0d2031023`; runs #50663542260 and #50663547267.
- PR #322 head: `37b085e0caa22c94178a6b1c53ed2b85171e82b9`; runs #50663563628 and #50663646200.
- Phase 3.34 PR #325 merged by squash at staging commit `5c2eee5f995595666959b9bfd3b488aa832a1c1d`.
- Phase 3.35 PR #326 merged by squash at staging commit `34a827109a0c2ec668380d92ad83c231a35ae1c2`.
- Phase 3.36 PR #327 merged by squash at staging commit `c579898a5d7f4a6b6dbceb8262fe9b2eee856bd2`.
- Post-merge staging workflow #3436 (`50719974970`) completed successfully. Rust guest runtime validation and migration readiness both passed.
- Exact-head push #3426 (`50718475968`) and PR #3427 (`50718496777`) both completed successfully for commit `3b8a84fef9d77acba3775790c88731a012316fda`.
- Post-merge staging workflow #3428 (`50718721354`) completed successfully on `34a827109a0c2ec668380d92ad83c231a35ae1c2`; Rust guest runtime validation and migration readiness jobs passed.

## Implemented

- Multi-object wait tests verify lowest-index selection when multiple objects are signaled, validation of every handle before accepting an immediate result, and completion when a later object is signaled.
- Guest process sessions now latch a first-start state until reset.
- Imported process wait objects distinguish resettable process-start state-change signals from terminal process exit.
- Added process-start notification, waiter completion, ResetSignal and is_signaled behavior with deterministic tests.
- No commercial-title compatibility or device performance claim is made.

## Verification and blockers

- Exact-head PR CI passed for both PRs, including Rust guest runtime validation and migration readiness.
- The GitHub combined-status endpoint returned no individual status records; workflow job conclusions are the available evidence.
- Latest post-merge staging workflow #3428 is confirmed successful on `34a827109a0c2ec668380d92ad83c231a35ae1c2`.
- No physical Nothing Phone 3a A059 test was performed.
- The completed final report for the referenced Switch-emulator Deep Research session has not been verified in repository evidence; assumptions remain repository-evidence-based.

## Next phase

1. Route the real Rust guest execution/scheduler turn through the coordinator's controlled mutation path so process-start and terminal reconciliation occurs on every process turn.
2. Integrate process/thread resource retirement with terminal process release and verify waiter wake/terminal delivery when importer and target alternate execution turns.
3. Continue Horizon service-session IPC and synchronization objects in separate ABI-backed, deterministic phases; mutex/semaphore work remains separate.

## Phase 3.32 — duplicate wait-target regression

- Feature branch: `rust/phase-3.32-duplicate-wait-targets`.
- Base staging commit: `0645f604958ffcb1e33e2679db16a63b68b0065e`.
- Added a deterministic Rust regression in `guest_sync_runtime.rs`: two distinct handle aliases for the same unsignaled event are registered in one wait; signaling the event must produce exactly one completion and preserve the first matching index (0).
- This is a test-only guard; runtime behavior is unchanged.
- Post-merge staging workflow for `0645f604`: run #50676231608 completed successfully. Rust unit/integration tests, host static library, Android ARM64 cross-build, artifact verification and migration-readiness passed.
- Exact-head push and PR workflows for Phase 3.32 are pending; no merge has occurred.
- No physical Nothing Phone 3a validation is established.

Next: inspect CI on the exact Phase 3.32 head, then audit timeout/cancellation ordering and process-notification fan-out only where a real process-manager owner can call it. Mutex/semaphore work remains separate.


## Phase 3.33 — signal versus timeout ordering

- Feature branch: `rust/phase-3.33-timeout-signal-ordering`, based on staging `d67ad6d54ccbc39d4feae607e81323a5e4e3baf2`.
- Added deterministic Rust regressions for the two serialized boundary orders: signal at virtual time 4 before a deadline at 5, then advance to 5; and advance to the deadline at 5 before signaling.
- Expected arbitration is defined by runtime event order: the first completion retires the pending wait; a later competing event cannot enqueue a second completion. Signal-first yields Success/index 0; timeout-first yields TimedOut/index -1.
- This phase does not assert a cross-thread simultaneous race or real-time kernel scheduling semantics.
- CI has not yet run for this feature head; do not merge until Rust, host static library and Android ARM64 checks pass.
- Next: inspect the exact-head CI results and fix any failures; only then merge and verify staging.


## Phase 3.34 — cancellation versus timeout arbitration

- Feature branch: `rust/phase-3.34-cancellation-timeout-arbitration`, based on staging `393bd6fb8b22dcb6994d9bccb731900e04c09aac`.
- Added deterministic regressions proving cancellation of a pending timed wait wins over a later virtual-time deadline, and that cancellation requested after a timeout is retained for the thread's next wait (matching the existing deferred-cancellation behavior).
- These tests exercise serialized runtime calls only; they do not claim simultaneous cross-thread race semantics.
- Exact-head Rust, host static-library and Android ARM64 CI must pass before merge. Post-merge staging CI must be verified.
- Next: inspect real process-manager notification fan-out and identify the correct lifecycle owner before adding behavior; mutex/semaphore SVC support remains unimplemented and requires verified ABI evidence.


## Phase 3.35 — Rust process identity registry migration

- Feature branch: `rust/phase-3.35-rust-process-manager-registry`, based on verified staging `5c2eee5f995595666959b9bfd3b488aa832a1c1d`.
- Added `guest_process_manager.rs`, a Rust-owned port of the legacy process manager's manager-scoped identity and process-ID registry. It preserves move-only token ownership, monotonic non-reused process IDs, Created/Running/Exited transitions, manager-instance isolation, release-only-after-exit and fail-closed ID exhaustion.
- Exported the module from the Rust core and included its ABI self-check. Added deterministic state-transition, invalid/foreign/stale token, no-ID-reuse, exhaustion, 2,048-cycle and concurrent-allocation regressions.
- Scope boundary: this registry does not yet own `GuestProcessSession`, `GuestRoundRobinScheduler` or `GuestSyncRuntime`. It does not automatically invoke `notify_process_started` or `notify_process_terminal`; those APIs remain explicit callbacks. No cross-process lifecycle fan-out or running-title compatibility is claimed.
- Exact-head PR and push CI for Phase 3.35 must pass Rust tests, host static-library compilation, Android ARM64 cross-compilation and artifact verification before merge. Post-merge staging CI must then be verified.
- Next: implement a Rust-owned multi-process session coordinator that owns/coordinates session, scheduler and sync-runtime lifetimes, and fans out process-start/terminal events to importing process runtimes. Prove waiter completion and process-generation isolation with deterministic tests before adding mutex/semaphore behavior.
- No Nothing Phone 3a device test or commercial-title compatibility/performance validation was performed in this phase.


## Phase 3.36 — Rust multi-process session coordinator

- Feature branch: `rust/phase-3.36-process-session-coordinator`, based on staging commit `34a827109a0c2ec668380d92ad83c231a35ae1c2`.
- Added `guest_process_coordinator.rs`. The coordinator owns the Rust process registry and one `GuestProcessSession`, `GuestRoundRobinScheduler` and `GuestSyncRuntime` per managed process. Creation binds the manager process ID to the process address-space owner identity.
- Added generation-scoped process-wait subscriptions. Start and terminal events fan out to importing process runtimes; a waiter outside the Ready synchronization boundary is deferred until its next coordinated turn. Already-started or terminal targets seed new imported handles from their current state.
- Start notifications are recorded once per imported process/generation, so a later ResetSignal remains cleared. Terminal notification must be delivered to every live importer before the target session can be released. Imported process wait-object state remains available after the target session is dropped.
- Added deterministic tests for process-start waiter completion, no replay after ResetSignal, terminal waiter completion and persistence after target release, post-start handle import, and foreign/self-process rejection.
- Scope boundary: the coordinator is now a Rust-owned lifecycle API, but the production emulator execution loop has not yet been routed through its crate-controlled `with_process_mut` turn boundary. This PR does not claim full Horizon multi-process execution or title compatibility. Synchronization callbacks are covered by host tests; no device test was run.
- Next: integrate the actual guest execution loop so scheduler turns are driven through the coordinator, then test multi-process wake and terminal delivery across alternating process turns and thread-resource retirement.


## Phase 3.37 — coordinator-driven Rust guest execution

- Feature branch: `rust/phase-3.37-coordinated-guest-execution`, based on verified staging commit `c579898a5d7f4a6b6dbceb8262fe9b2eee856bd2`.
- Added coordinator-owned APIs to enqueue a Ready thread and execute a bounded Rust AArch64 scheduler slice. Separate dispatch entry points accept the caller's verified SVC dispatcher, with an additional path using the coordinator-owned `GuestSyncRuntime`.
- Every coordinated scheduler turn now passes through the same mutation boundary that reconciles manager lifecycle and fans out process-start/terminal notifications before returning.
- Added real instruction-memory regressions that alternate one-instruction AArch64 NOP slices across two process sessions and prove each process retains its own CPU context, scheduler queue and manager lifecycle.
- Added an end-to-end guest `SVC #0x07 ExitProcess` regression: the target executes through the coordinator scheduler, reaches Stopped/Exited, wakes the importing process's blocked wait, and can be released while the importer's process handle remains signaled.
- Added an end-to-end guest first-slice regression: execution claims the process's first thread, the manager enters Running, imported wait completes, and ResetSignal remains cleared on the next coordinated turn.
- Scope boundary: this adds the actual execution-turn API and host execution tests to the Rust core. It does not yet route the existing Android JNI/diagnostic entry points through this API, or complete package/NPDM/ELF loading, authenticated thread-resource manager construction, or commercial title execution. No C++/Kotlin/Java files were changed in this phase and no Nothing Phone 3a device test was run.
- Next: connect Rust package/NPDM/ELF loading to coordinator process creation, bind authenticated thread policy and resource manager ownership, and provide the Rust-native Android application entry path. Do not claim live device launch until the app invokes this execution API end to end.
