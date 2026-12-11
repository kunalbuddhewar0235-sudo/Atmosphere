# Phase 1.23 — CreateThread/StartThread SVC validation and atomicity

## Bug found

The Android `CreateThread` SVC handler validated the output-handle pointer before validating the requested core and priority. Atmosphère's `CreateThread` source validates virtual core ID and process core-mask membership first, then validates priority and process priority-mask membership. This changed the observable error code when multiple arguments were invalid: an invalid output pointer could mask the earlier `InvalidCoreId` or `InvalidPriority` result.

## Correction

The handler now follows the source's core-before-priority validation ordering and publishes the output handle only after child-thread initialization. This also preserves resource-limit precedence over an invalid output pointer. If the final guest-memory handle write fails, the handler discards the still-unstarted child and retires its adapter, processor slot, synchronization handle, and TLS region; if rollback cannot be proven, the SVC boundary fails closed.

The implementation still intentionally maps the process-ideal core to host core 0 because the current executor has no Horizon process affinity mask. This is a documented host policy, not a claim of affinity equivalence.

## Regression coverage

`testGuestThreadCreateStartSvcValidationOrderAndAtomicity()` executes real guest A64 instruction sequences through SVC #8 and SVC #9. It tests:

- Invalid core + invalid priority + invalid output pointer returns `InvalidCoreId`.
- Invalid priority + invalid output pointer returns `InvalidPriority`.
- Invalid output pointer alone returns `InvalidPointer`.
- Direct-dispatch fixtures provide a valid creator thread ID; the production executor normally supplies this at the SVC boundary. The bad-output-pointer case also verifies no child thread or handle remains after rollback.
- A saturated 64-thread executor returns `LimitReached` before attempting to publish an invalid output handle.
- Rejected calls leave thread count, adapter count, processor slots, TLS regions, and sync handles unchanged.
- A test address space that passes write-range validation but fails the final handle write verifies rollback after child allocation, including preservation of the output memory sentinel.
- A valid CreateThread writes a real handle to guest memory; a following guest StartThread SVC consumes that handle and transitions the child from Initialized to Ready.

## Evidence and scope

Source reference: `libraries/libmesosphere/source/svc/kern_svc_thread.cpp`, `CreateThread` and `StartThread`. The SVC source checks core ID and process mask before priority and priority mask, then reserves thread resources and initializes/registers the thread. This phase tests the Android ABI boundary and transactional resource behavior. It does not add Horizon process affinity masks or scheduler behavior.
