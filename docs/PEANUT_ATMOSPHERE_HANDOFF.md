# Peanut Atmosphere development handoff

Updated: 2026-12-20

## Current phase

Phase 3.19 — connect the retryable guest thread-local-region (TLR) registry to
the real Rust guest-memory allocator and process-session address-space epoch.

## Branch and staging baseline

- Target: `android/accelerated-integration-staging` (never use master).
- Feature branch: `rust/phase-3.19-guest-memory-tlr-provider`.
- Staging baseline observed during this run:
  `4e1c202869680596b907afcfc69db9b05276742c`.
- Feature branch is four commits ahead and zero commits behind that baseline.
- Latest feature-branch commit during this run:
  `9988a6c28b27276ed83f47ff6a8a3ad0d40937c3`.
- No Phase 3.19 pull request was open at the time of this update.

## Implemented in this phase

- Rust GuestMemory packs eight 0x200-byte TLRs into each 4 KiB guest page.
- TLR pages are allocated top-down from a bounded guest runtime arena and
  avoid existing mappings.
- Released slots are zeroed before reuse; empty pages release committed memory.
- Allocator-owned pages reject generic unmap/protection/permission-lock changes.
- GuestProcessSession implements the provider over its owned GuestMemory.
- Address-space identity and lifecycle generation protect retry cleanup against
  stale virtual addresses after process reset/recreation.
- Host regression tests cover allocation, exhaustion, reuse, zeroing, mapping
  collisions, protected pages, invalid/double release and process lifecycle.
- Corrected the process-provider test to assert a nonzero address-space identity
  rather than equating it to the process owner ID.

## CI and verification

- No workflow runs or status checks were returned for the latest feature commit
  at the time of this handoff.
- Host Rust tests, Android ARM64 build and native/Android integration checks
  have not yet been confirmed in this run.
- Do not merge until the required PR checks pass and staging CI is rechecked.

## Blockers and limitations

- TLR allocation is not yet part of the guest CreateThread SVC transaction.
- The scheduler/CPU context does not yet receive the real guest TLS pointer.
- No Nothing Phone 3a device test has been performed for this phase.
- No commercial game compatibility or performance claim is implied.

## Next phase

1. Open/validate the Phase 3.19 PR and run the repository's host Rust,
   native, and Android ARM64 CI.
2. Inspect every failing job log and fix issues on the feature branch.
3. After merge and staging CI pass, integrate TLR allocation and rollback into
   CreateThread SVC and propagate the guest TLS pointer into the thread context.
