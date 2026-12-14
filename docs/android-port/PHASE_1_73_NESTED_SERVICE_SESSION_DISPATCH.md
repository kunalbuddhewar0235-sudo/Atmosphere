# Phase 1.73 — nested service-session dispatch

## Scope
This phase adds a targeted regression for the transport-neutral guest service-session dispatch context.

## Behavior exercised
- A synchronous request on session A may call a different session B on the same host thread.
- While B is dispatching, a callback into the already-active session A is rejected as `SessionBusy`.
- B can still complete its reply, and A can then publish its own reply transactionally.
- Both sessions close normally after the nested request unwinds.

## Evidence boundary
This verifies re-entrant host dispatch policy only. It does not implement HIPC/TIPC packet decoding, domain objects, named-port discovery, or additional Horizon service semantics.
