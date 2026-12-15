# Phase 1.73 — service-session close during active dispatch

## Change

Add a lifecycle regression for the race between synchronous service dispatch and session close. While a request is blocked inside its endpoint, `close()` must return `SessionBusy`, leave the session `Open`, and preserve the active endpoint. Once the request completes, a subsequent close may succeed.

## Evidence and scope

This validates the transport-neutral session lifecycle already implemented in Phase 1.69–1.72. It does not implement HIPC/TIPC encoding, domain objects, descriptors, service command IDs, or guest kernel scheduling.

## Validation

The existing serialized endpoint fixture deterministically holds a dispatch in flight while the test attempts close. It also checks that normal completion and subsequent close still pass.
