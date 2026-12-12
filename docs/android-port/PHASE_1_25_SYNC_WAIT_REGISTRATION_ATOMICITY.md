Phase 1.25 — atomic guest synchronization wait registration

## Finding

Wait registration spans the pending-wait index and per-object waiter backlinks. A partial insertion failure could leave a waiter visible from one object but absent from the pending registration, causing inconsistent wake/cancel behavior.

## Correction

The synchronization runtime now rolls back every waiter backlink and the pending record when any registration insertion fails. A regression injects failure after the first link, verifies no partial registration survives, then retries successfully with the same thread.

## Scope

Host-side synchronization bridge atomicity only; this does not claim full Horizon kernel synchronization semantics.
