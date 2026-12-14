# Phase 1.73 — nested cross-session IPC deadlock prevention

## Finding

The same-thread same-session recursion guard added in Phase 1.72 prevents self-locking, but it does not prevent a cross-thread lock cycle. Thread A can hold session A and synchronously call B while thread B holds B and synchronously calls A. If nested calls wait on the target session's non-recursive dispatch mutex, both threads can deadlock.

## Change

Top-level synchronous requests continue to block and serialize on the session dispatch mutex. A request made while the current thread is already dispatching any session now attempts to acquire the target session mutex with `try_lock`. If another dispatch owns it, the nested request returns `SessionBusy` immediately. Same-session recursion retains its earlier explicit guard.

## Regression coverage

A two-party gate starts opposite A-to-B and B-to-A nested requests concurrently. Both outer dispatches must finish successfully, both nested requests must return `SessionBusy`, and both sessions must close cleanly. Existing top-level serialization and independent-session nesting tests remain in place.

## Scope

This is a transport-neutral session concurrency safeguard. It does not implement Horizon HIPC/TIPC wire formats, command decoding, domain objects, or service-specific behavior.
