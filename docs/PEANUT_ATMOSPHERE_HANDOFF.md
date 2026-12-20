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
- Feature branch is 19 commits ahead and zero commits behind that baseline.
- Current feature-branch head:
  `43eca7101b0bdd65bec28fd4e8a3e427ccca1824`.
- Pull request #309 is open against staging: https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/309.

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
- Each process address space receives an atomic globally unique identity distinct from its owner process ID; reset clears that identity and the session generation invalidates old reservations.
- Old registry records are retained across a different provider identity until whole-address-space destruction is explicitly confirmed.

## CI and verification

- Exact-head push workflow #50650946879 is queued.
- Independent PR workflow #50650951292 is in progress and currently installing the Android NDK; Rust tests and ARM64 build steps have not started yet.
- Host Rust tests and Android ARM64 cross-build are not yet confirmed for this exact head. The current pipeline includes Rust unit/integration tests, host static-library build, ARM64 cross-build, artifact verification and migration-readiness; it does not establish a physical-device run or legacy native C++ regression completion.
- Do not merge until the required PR checks pass and staging CI is rechecked.

## Blockers and limitations

- TLR allocation is not yet part of the guest CreateThread SVC transaction.
- The scheduler/CPU context does not yet receive the real guest TLS pointer.
- No Nothing Phone 3a device test has been performed for this phase.
- No commercial game compatibility or performance claim is implied.

## Next phase

1. Track both exact-head workflows until Rust tests, host static library, Android ARM64 artifact verification and migration-readiness pass.
2. Inspect every failing job log and fix issues on the feature branch; do not merge while either workflow is pending or failed.
3. After merge and post-merge staging CI pass, integrate TLR/processor ownership into the CreateThread resource transaction and propagate TPIDRRO_EL0 into the guest thread context.
