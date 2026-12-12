# Phase 1.31 — Shared process identity and multi-process resource isolation

## Scope

This phase adds a shared process-manager identity domain for the Android host runtime. It does not turn the synchronous executor into a Horizon process manager or scheduler. The shared manager tracks process identity and lifecycle only; each executor continues to own a private guest address space, GuestProcessSyncRuntime, handle table, SVC registry, JIT adapters, TLS bookkeeping, and exclusive monitor.

Default GuestProcessExecutor instances share one application-scoped manager. Tests or embedding code may inject a std::shared_ptr<GuestProcessManager> to establish an explicit identity domain. Process IDs are monotonic and are not recycled within a manager.

## Changes

- Add GuestProcessManager, with mutex-protected process creation, Created -> Running -> Exited transitions, state queries, and terminal release.
- Give GuestProcessManager a monotonic, overflow-safe process-ID allocator. Concurrent process creation is serialized at the manager boundary.
- Add GuestProcessSyncRuntime::createProcessRecordWithId() so an executor's private synchronization runtime can register the ID allocated by the shared manager.
- Make the default executor constructor use a shared application manager and add an injectable-manager constructor for explicit runtime scopes.
- Coordinate manager lifecycle transitions with executor create, finish-loading, terminal cleanup, and reset.
- Keep guest object handles, pending waits, thread ID indexes, and completion queues local to each executor. Do not share the current runtime wholesale: its internal indexes are keyed by local thread IDs and its handle table is a per-process namespace.
- Retain the existing sparse 4 KiB guest-memory backing and generic ARM64 build baseline from Phase 1.30. Manager locking is confined to process lifecycle operations, not guest instruction execution or memory access.

## Bugs and risks addressed

- Independent executors previously allocated process IDs from separate sync runtimes, so their numeric IDs could collide despite representing separate address spaces. Default executors now draw from the same process manager.
- Sharing the whole synchronization runtime would have merged per-executor thread ID indexes, handle tables, pending waits, and completion queues. This phase deliberately avoids that unsafe shortcut and tests object isolation.
- Process-manager records could otherwise be dropped while an executor's synchronization resources were still being reset. Executor reset now terminates the manager record, tears down its private sync runtime, and only then releases the manager identity.
- Manager allocation and lifecycle queries are protected by a mutex so concurrent executor creation cannot issue the same PID or race registry mutations.
- The allocator does not recycle IDs, including after terminal release, avoiding stale process IDs aliasing a later process in the same manager.

## Regression coverage

The native execution smoke suite now creates two executors with one injected manager and verifies:

- distinct process IDs in a shared manager;
- separate guest address spaces mapping the same guest VA with different values;
- separate sync runtime instances and distinct event objects;
- both processes transition to Running independently;
- stopping process A marks only A Exited, releases A's address space, and leaves B's address space, event, and Running state intact;
- terminal manager records remain observable until their executor resets, then are reclaimed independently.

The existing process ownership, process-thread termination, handle lifetime, SVC, TLS, sparse 4 GiB mapping, exclusive-monitor, and Android APK tests remain in the full validation workflow.

## Device considerations

- The shared manager adds a small registry entry per live executor-owned process and takes its mutex only for process creation and lifecycle transitions.
- Guest memory remains sparsely backed in 4 KiB pages, so large logical mappings do not eagerly consume equivalent host RAM.
- No device-specific CPU ISA is forced. The generic arm64-v8a baseline remains appropriate for the heterogeneous Snapdragon 7s Gen 3 CPU complex.
- The existing 4 GiB guest mapping figure remains a logical address-space limit, not a fixed 4 GiB physical-RAM allocation.
- No on-device latency, battery, thermal, or frame-rate benchmark is claimed. The test establishes correctness and build compatibility, not a measured speedup.

## Current boundary

This is a shared host-side identity registry, not a full shared Horizon kernel. Process-local guest handles are intentionally not transferable between executors yet. A future kernel-object/capability layer must define process-scoped handle translation and authorization before cross-process handle duplication or waits are enabled. There is also no verified implementation here of Horizon page tables, physical page allocation, kernel capabilities, or commercial Switch game compatibility.
