# Phase 0.71: cooperative guest synchronization primitives

## Source evidence reviewed

The repository's Atmosphère sources were inspected before implementation:
- `libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp`: the 64-bit `WaitSynchronization` SVC path validates handle counts and user pointers, resolves handles to synchronization objects, converts positive nanosecond timeouts to timer ticks, invokes the kernel wait path, and includes wait cancellation.
- `libraries/libmesosphere/source/kern_k_synchronization_object.cpp`: `KSynchronizationObject::Wait` checks already-signaled objects, handles zero timeout and cancellation, links per-thread waiter nodes, and begins a scheduler-managed wait. Notification unlinks wait nodes and ends the wait.
- `libraries/libmesosphere/include/mesosphere/kern_k_synchronization_object.hpp`: synchronization objects maintain waiter lists and expose signaled-state and notification behavior.
- `libraries/libstratosphere/source/os/os_mutex.cpp`: mutex ownership, recursion policy, lock nesting and owner-checked unlock are explicit.
- `libraries/libstratosphere/source/os/impl/os_internal_busy_mutex_impl.os.horizon.hpp`: Horizon busy-mutex implementation uses acquire-exclusive load, store-exclusive retry, WFE, CLREX and release store.
- `libraries/libvapours/include/vapours/util/arch/arm64/util_atomic.hpp`: ARM64 atomic helpers distinguish relaxed operations from acquire/release operations and use exclusive load/store sequences for read-modify-write operations.

These files provide source evidence for the concepts, not a complete reverse-engineered ABI specification for all Horizon synchronization services.

## Implemented diagnostic model

`CooperativeSyncDomain` provides deterministic host-side operations for a serialized guest execution model:
- FIFO mutex contention with direct ownership handoff.
- Owner validation and recursive self-lock rejection.
- Wait-for-chain cycle detection for simple mutex deadlocks.
- Condition wait that queues the thread and releases its mutex.
- Condition signal that makes a waiter runnable only after it reacquires the associated mutex; when occupied, the waiter is queued for direct handoff.
- Explicit cancellation of a condition wait with mutex reacquisition.
- Aligned 32-bit and 64-bit guest-memory load/store/compare-exchange operations, serialized by a domain lock.

The Android diagnostic exercises contention, direct handoff, self-deadlock, a two-thread wait cycle, condition wait/signal, signal while mutex-contended, and 32/64-bit atomic operations plus invalid alignment/width cases.

## Deliberate limitations

This is not a Horizon kernel implementation. It does not expose Horizon SVC numbers, handle tables, kernel synchronization objects, real scheduler sleep/wake, timeout conversion, priority inheritance, recursive mutex ABI, cancellation semantics matching Horizon, or process/thread priorities.

The atomic helpers operate on guest address-space bytes under a host mutex and provide a deterministic serialized test model. They do not emulate ARM64 LDAXR/STXR/STLXR/CLREX, the architectural exclusive monitor, shareability domains, cache coherency, or guest memory-order behavior across truly parallel cores. Dynarmic's unsupported exclusive-access path remains a separate implementation gap.

No commercial Switch title compatibility is claimed.
