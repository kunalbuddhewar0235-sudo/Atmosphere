# Phase 1.46 — Address-Space Budget, Reset Isolation and Stale-Resource Stress

## Scope

Audit the mapped guest address-space backing budget, clear/recreate semantics, TLS arena reclamation, and executor-held TLS cleanup records. Keep lazy backing allocation and keep reset/cleanup work out of guest instruction and frame-presentation paths.

## Defects found and corrected

### Fragmented mappings could overcommit host backing

The address-space budgetBytes_ previously limited only logical mapped guest bytes. Each tiny mapping had its own backing-page vector, so many one-byte mappings could each commit a 4 KiB host page while consuming very little logical mapping budget. A highly fragmented workload could therefore exceed the intended per-process host-memory ceiling.

The fix introduces an explicit committed-backing budget alongside the logical VA budget:

- Both budgets default to the existing 4 GiB ceiling.
- The constructor supports an optional separate backing ceiling for constrained tests and configurations.
- The backing ceiling is page-granular, with a minimum of one backing page.
- map(..., initialData) checks the entire backing requirement before allocating any pages.
- Lazy writes count every missing page before committing. If all touched pages are already backed, the operation returns after that single scan; only writes that need new pages enter the second allocation pass.
- New TLS pages use the same committed-backing ceiling as normal guest mappings.
- Unmap, TLS release and clear() continue to return committed backing bytes to zero.

A budget rejection therefore occurs before any pages for the requested write are committed. A host allocation failure after a successful budget preflight may leave earlier zero-filled pages committed, but guest-visible bytes are not partially written and the backing limit is still respected.

### Stale TLS cleanup could alias a new address-space epoch

MappedGuestAddressSpace::clear() resets its deterministic TLS virtual-address arena. A stale cleanup record holding only a numeric TLS address could therefore match a newly allocated slot at the same VA after clear. An old cleanup attempt could release the new slot.

The fix gives each mapped address-space instance a non-recycled host identity and a lifecycle generation that advances on every clear():

- GuestAddressSpace exposes lifecycle identity/generation for host-side teardown bookkeeping.
- MappedGuestAddressSpace receives a monotonically allocated instance identity and increments its reset generation when clear() invalidates all mappings and TLS pages.
- GuestThreadLocalRegionRegistry records the owning address-space identity and generation.
- Release/retry operations reject records belonging to a different address-space instance.
- A record from an earlier generation of the same instance is discarded as already invalidated, without calling release on a possibly reused address.
- Executor thread-creation reservation is bound to the address-space epoch; publishing a TLS address revalidates that epoch.

Identity and generation exhaustion fail closed rather than recycling tokens.

## Regression coverage

The expanded mapped_guest_address_space_test verifies:

- A spanning write across adjacent fragmented mappings fails before committing any pages when the backing budget is insufficient.
- Unmapping a committed region returns its backing allowance so another region can use it.
- Initial-data mappings reject backing-budget exhaustion without changing mapping/backing counters.
- TLS page backing and ordinary mapping backing share the same physical ceiling.
- 128 repeated map/write/TLS/clear/reallocate cycles return mapping and backing counters to zero and verify that fresh TLS bytes are zero-filled.
- A stale registry entry cannot release a new TLS allocation at the same numeric VA after clear().
- The thread-creation retry path detects a reset epoch even when the pending-failure count is zero, clears stale live records, and does not release the new allocation.
- A registry entry from one address-space instance cannot release a same-VA TLS slot in another instance.
- Separate address spaces remain content-isolated even when their deterministic TLS VAs match.

The test remains part of the existing host-native C++ regression command in Android CI.

## Nothing Phone 3a impact

The default memory ceilings remain 4 GiB logical and 4 GiB committed backing; neither is preallocated. Existing lazy page commitment is preserved. The new full-range page counting happens only on writes that need new backing; ordinary reads do not allocate. TLS identity checks occur during allocation publication and cleanup, not during guest instruction execution or frame presentation.

No additional host threads, GPU work, or forced FPS/resolution policy were introduced. This hardening reduces the risk that fragmented guest mappings exceed the intended memory ceiling and prevents stale teardown from releasing a reused TLS slot. No device performance gain is claimed without a measured Nothing Phone 3a benchmark.

## Validation

Pending GitHub Actions on this branch. The phase requires the mapped address-space reset/budget regressions, complete native C++ suite, Android unit tests/lint, main ARM64 APK verification, and isolated Dynarmic CPU smoke APK verification to pass.