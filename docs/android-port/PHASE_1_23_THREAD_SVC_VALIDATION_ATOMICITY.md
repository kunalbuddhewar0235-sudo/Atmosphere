# Phase 1.23 — CreateThread/StartThread SVC validation and atomicity

## Bug found

The Android `CreateThread` SVC handler validated the output-handle pointer before validating the requested core and priority. Atmosphère's `CreateThread` source validates virtual core ID and process core-mask membership first, then validates priority and process priority-mask membership. This changed the observable error code when multiple arguments were invalid: an invalid output pointer could mask the earlier `InvalidCoreId` or `InvalidPriority` result.

## Correction

The handler now follows the source's core-before-priority validation ordering. It preflights the output pointer after those ABI checks but before allocating host-side adapters/TLS/handles, preserving transactional cleanup and avoiding unnecessary resource allocation.

The implementation still intentionally maps the process-ideal core to host core 0 because the current executor has no Horizon process affinity mask. This is a documented host policy, not a claim of affinity equivalence.

## Regression coverage

`testGuestThreadCreateStartSvcValidationOrderAndAtomicity()` executes real guest A64 instruction sequences through SVC #8 and SVC #9. It tests:

- Invalid core + invalid priority + invalid output pointer returns `InvalidCoreId`.
- Invalid priority + invalid output pointer returns `InvalidPriority`.
- Invalid output pointer alone returns `InvalidPointer`.
- Rejected calls leave thread count, adapter count, processor slots, TLS regions, and sync handles unchanged.
- A valid CreateThread writes a real handle to guest memory; a following guest StartThread SVC consumes that handle and transitions the child from Initialized to Ready.

## Evidence and scope

Source reference: `libraries/libmesosphere/source/svc/kern_svc_thread.cpp`, `CreateThread` and `StartThread`. The SVC source checks core ID and process mask before priority and priority mask, then reserves thread resources and initializes/registers the thread. This phase tests the Android ABI boundary and transactional resource behavior. It does not add Horizon process affinity masks or scheduler behavior.
