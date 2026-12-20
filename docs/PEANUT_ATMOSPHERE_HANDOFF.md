# Peanut Atmosphere development handoff

Updated: 2026-12-21

## Current phase

Phase 3.31 — deterministic multi-object wait regression coverage.

## Branch and staging baseline

- Integration target: `android/accelerated-integration-staging` (never use master).
- Staging baseline: `53298f5566fc86a51b3d62f5ff354f6721090437` (Phase 3.30).
- Feature branch: `rust/phase-3.31-multi-object-wait-regressions`.
- First feature commit: `f0970d343123843bf8df6abba0d0006c6d61862b`.
- PR #321: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/321 (open; targets staging).

## Verified staging state

- Staging includes Rust wait synchronization SVC dispatch, multi-handle decoding, blocked registration, event/thread/process wait targets, timeout, cancellation, completion delivery, and scheduler wake integration.
- Phase 3.30 exact-head push workflow run #50663070047 completed successfully.
- Its Rust guest runtime validation job passed all Rust unit/integration tests, host static-library build, Android ARM64 cross-build, and artifact verification.
- A second run #50663266788 was cancelled; it is not counted as a failure.
- No physical Nothing Phone 3a validation is established by these host/CI results.

## Phase 3.31 change

- Added deterministic regression coverage for lowest-index selection when multiple wait targets are already signaled.
- Added validation that an invalid later handle is rejected even when an earlier target is already signaled.
- Added coverage that signaling the second target of a blocked multi-object wait reports index 1 and retires the pending completion cleanly.
- Runtime implementation was not changed; this phase locks down existing semantics before further expansion.

## Verification and blockers

- PR #321 head: `88eb6994793ead9e1cee3a15ab3af26e5a9acca4`.
- Exact-head push workflow #50663518254 is queued; no PR workflow or combined status is visible yet.
- No local test command was run in this environment; CI evidence is pending.
- Do not merge until Rust host tests, native/Android CI and required checks pass.
- The completed final report for the referenced Switch-emulator Deep Research session has not been verified in the repository; assumptions remain repository-evidence-based.

## Next phase

After Phase 3.31 CI and merge verification, inspect and test the remaining Horizon synchronization gaps (especially multi-wait duplicate-object behavior, cancellation races and timeout ordering) before adding mutex/semaphore/address-arbitration semantics. Do not duplicate existing wait/timeout/cancel functionality.
