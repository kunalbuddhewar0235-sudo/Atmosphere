# Phase 1.34 — guest thread startup policy and lifecycle hardening

## Bug found

The verified Atmosphere `CreateThread` path resolves
`IdealCoreUseProcessValue` through the current process's ideal core and then
checks the requested core against that process's core mask
(`libraries/libmesosphere/source/svc/kern_svc_thread.cpp`). The Android
service adapter accepted only the four virtual-core range, then hardcoded the
process-ideal sentinel to core zero. It did not enforce a process core mask.
Consequently a guest process restricted to a subset of virtual cores could
create a child thread with an affinity that Atmosphere would reject.

## Correction

- Added a process-scoped four-virtual-core affinity policy to
  `GuestProcessExecutor`.
- The policy can be configured only while the process is Created or Loading
  and before any guest thread is present. Invalid masks, empty masks, invalid
  ideal cores, and ideal cores excluded by the mask are rejected.
- The default compatibility profile is all four Switch virtual cores enabled
  with ideal core zero. The process loader must replace this fallback with
  NPDM-derived affinity when that metadata is wired into the Android loader.
- `CreateThread` now resolves the process-ideal sentinel through that policy
  and rejects explicit cores excluded by the process mask before priority or
  child-resource allocation. This follows the source-verified validation order.
- Reset restores the documented fallback policy so a reused executor cannot
  inherit stale process affinity from a prior guest process.

## Regression coverage

The host-native thread SVC integration test now verifies that:
- an invalid policy whose ideal core is outside its mask is rejected;
- `IdealCoreUseProcessValue` resolves to configured ideal core 2;
- an explicit request for core 0 is rejected when the process mask permits only
  core 2; and
- rejection allocates neither a new thread record nor a synchronization handle.

Existing production Dynarmic coverage continues to exercise X18 CFI startup,
TPIDRRO_EL0 TLS reads/writes, isolated per-thread TLS values, stale-pointer
revocation while sibling TLS slots share a backing page, retryable TLS release,
and repeated create/start/execute/terminate/reap cycles.

## Nothing Phone 3a constraints

- Keep the guest-visible topology at four Switch virtual cores; do not map guest
  core IDs directly to Android CPU IDs or pin host threads to big/little cores.
- Keep the cooperative single-owner execution contract; affinity metadata is
  recorded and validated, not used to create unmeasured host parallelism.
- Preserve lazy guest-memory backing and the logical 4 GiB mapping ceiling.
  This ceiling is not a physical reservation and must not be treated as a
  per-thread allocation.
- Do not force 90/120 FPS, alter guest resolution, or claim thermal/performance
  gains without on-device profiling.

## Remaining gates and limits

A green unified Android CI run is required, including Dynarmic execution,
shader/SPIR-V generation, complete host-native tests, Android unit tests/lint,
ARM64 APK verification, and the isolated ARM64 CPU smoke APK.

The all-core/ideal-zero policy is a fallback until NPDM process affinity is
connected to the loader. This phase does not implement Horizon priorities,
core-mask parsing from NPDM, preemptive scheduling, or commercial game
compatibility.
