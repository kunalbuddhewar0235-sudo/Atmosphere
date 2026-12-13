# Phase 1.43 — Handle Lifecycle and Duplicate/Close Interleaving Stress

## Scope

Stress the guest handle ownership lifecycle across repeated duplicate, close, thread termination, process termination and slot reclamation. The tests model operation interleavings as deterministic serialized call sequences, matching the executor's single-owner contract.

## Audit outcome

The Phase 1.42 audit corrections provide the required table primitives: LIFO slot reuse, generation-tagged handles, atomic batch resolution and release of table-owned references outside the table mutex. The existing runtime lifecycle paths already re-home a thread's cached handle when its mapped alias closes, retain unhandled live threads until termination, and reclaim exited thread/process records after their final guest handles close.

This phase found no additional production-code defect in those serialized lifecycle paths. It therefore adds focused stress coverage rather than changing synchronization or adding an unsupported claim that `GuestProcessSyncRuntime` itself is safe for concurrent host-thread calls.

## Tests added

### Repeated thread alias lifecycle — 128 cycles

- Reuse the same guest thread and observer IDs after each complete reclamation.
- Create a primary thread handle and three duplicate aliases; submit an observer wait on one alias.
- Close the primary handle, verify the cached thread-handle lookup re-homes to a valid alias, then duplicate that surviving alias.
- Close the re-homed alias and repeatedly close the remaining aliases in an order that forces lookup re-homing.
- Verify duplicate operations against closed numeric handles fail and clear their output handle.
- Close every guest alias while the observer wait still retains the object. Verify the live thread remains terminable even though no guest handle remains.
- Terminate the thread, verify exactly one observer completion, acknowledge it, and register the same guest thread ID again.
- Verify the replacement handle differs from all prior cycle handles, then terminate and close all remaining records.

### Process-owned child teardown with aliases — 64 cycles

- Create a process and a chain of duplicate process handles, then close the earlier aliases in order.
- Register two process-owned child threads and duplicate each child handle.
- Have the two children wait on each other's handles while two external observer threads wait on the child exit handles.
- Close the original child handles and verify the duplicate aliases remain discoverable through the thread-handle lookup.
- Close the original process aliases and verify a duplicate of a closed process handle is rejected with a zero output.
- Terminate the process. Verify child-owned waits are discarded before child signaling, no child completion is published, both external observers receive exactly one completion, and both child handles remain valid until their final aliases close.
- Close the final child and process aliases, verify process/thread ownership is reclaimed, then close the observer threads.
- At the end of every cycle, verify zero open handles, pending waits and queued completions.

## Concurrency boundary

`GuestProcessHandleTable` protects its own slot storage with a mutex. The higher-level `GuestProcessSyncRuntime` maps and wait queues are owned by the serialized guest executor and are not independently synchronized for concurrent host-thread access. These tests intentionally interleave API operations in a deterministic sequence; they do not create simultaneous duplicate/close calls and do not assert a thread-safety guarantee that the runtime does not currently provide.

## Device impact

No production code, GPU path, Dynarmic execution path, allocation policy or frame scheduling path was changed. The added work runs only in the host-native regression suite. The fixed handle table and guest runtime hot paths are unchanged. The complete CI workflow validates regression tests and Android ARM64 build artifacts; physical Nothing Phone 3a testing remains a separate gate.
