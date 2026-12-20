# Peanut Atmosphere development handoff

Updated: 2026-12-20

## Current phase

Phase 3.23 — atomic blocked-thread wake and scheduler admission.

## Branch and staging baseline

- Target: `android/accelerated-integration-staging` (never use master).
- Staging baseline: `43acc4f6b21c259ed86feb8ae5be40fe2d1c20c3` (Phase 3.22).
- Feature branch: `rust/phase-3.23-atomic-thread-wake`.
- Current feature head: `136d1fc81b87b408b958c09591c53e43fd835c38`.
- Feature branch is 3 commits ahead and 0 behind the staging baseline.
- PR #313 is open: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/313.

## Implemented

- Added `GuestRoundRobinScheduler::wake_blocked_thread` to coordinate Blocked -> Ready with FIFO admission.
- If queue allocation or ticket allocation fails after the state transition, restore the thread to Blocked; report a distinct rollback-failure result if rollback itself violates invariants.
- Added deterministic regressions for successful wake/admission and execution, ticket exhaustion rollback, and missing/non-blocked thread rejection.
- Added `GuestProcessSession::rollback_resumed_thread` with strict process/thread-state validation.
- Scope is limited to the existing cooperative scheduler abstraction; it does not claim full Horizon wait-object, timeout, priority or preemption semantics.

## CI evidence

- Staging workflow for Phase 3.22 commit `43acc4f6b21c259ed86feb8ae5be40fe2d1c20c3` passed: run #50656512645.
- Phase 3.23 exact-head push run #50657046276 is in progress; checkout is running and Rust/Android steps have not started.
- Independent exact-head PR run #50657052225 is queued.
- Do not merge until exact-head push and independent PR workflows pass, and then verify post-merge staging CI.
- No physical Nothing Phone 3a test was performed.

## Blockers and limitations

- The public tree does not contain a verifiable completed final report for the referenced Switch-emulator Deep Research session; implementation assumptions remain repository-evidence-based.
- Full Horizon synchronization objects (events, mutexes, semaphores, address arbitration and timeout wakeups) remain unimplemented.
- No commercial title compatibility or native-resolution/native-frame-cadence performance claim is made.

## Next phase

1. Complete exact-head and independent PR CI for Phase 3.23; inspect logs and fix failures on this feature branch.
2. Merge only after all required checks pass and verify staging CI.
3. Next dependency step: add a typed, process-owned synchronization wait/wake object model with deterministic host tests, then connect SVC/IPC dispatch without bypassing scheduler admission.
