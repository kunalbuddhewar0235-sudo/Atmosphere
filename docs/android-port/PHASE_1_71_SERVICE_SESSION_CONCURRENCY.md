# Phase 1.71 — Service-session concurrency regression

## Scope

This phase hardens the concurrency evidence for the transport-neutral service-session layer introduced in Phase 1.70. It does not introduce an HIPC/TIPC wire decoder or claim compatibility with commercial Horizon services.

## Change

The native service-session regression now runs two guest-service requests concurrently against one session and a deliberately blocking endpoint. It verifies that the second request cannot enter the endpoint while the first is in flight, that endpoint concurrency never exceeds one, and that both request replies are published independently after the serialized dispatch completes.

## Validation

- The test uses separate request/reply storage for each caller.
- Endpoint call count and maximum simultaneous dispatch count are synchronized and asserted.
- Existing validation for null requests, request/reply size limits, rejected dispatch, thrown exceptions, closed sessions and transactional reply preservation remains in place.

## Boundaries

The session accepts opaque request/reply bytes. HIPC/TIPC framing, descriptors, domain objects, named-port discovery and commercial service command semantics remain unsupported until their source-verified contracts are implemented.
