# Phase 1.33 — Per-executor concurrency safety and process ownership enforcement

## Scope

Serialize concurrent host calls into one GuestProcessExecutor, prevent callers with only a numeric PID from mutating another process manager record, and provide scoped access to executor-owned synchronization and guest memory. This remains a synchronous host executor; it is not a multi-host-thread Horizon scheduler.

## Bugs found and corrected

### 1. Executor state was not serialized

GuestProcessExecutor exposed lifecycle, thread, SVC, JIT, TLS, and process cleanup methods that directly mutated shared maps and session state without a per-instance lock. Two callers could race operations such as thread creation versus reset, runSlice versus process stop, or terminate versus reap.

Added one per-executor recursive mutex and guarded public state/lifecycle operations, including:
- create, beginLoading, finishLoading, reset, and requestStop;
- process/thread state queries and thread lifecycle operations;
- create/start/discard/terminate/reap guest-thread paths;
- SVC handler registration and dispatch;
- runSlice and adapter/processor/TLS bookkeeping queries.

Recursive locking is intentional: verified SVC callbacks may re-enter executor methods, and transactional failure paths call reset while the executor already owns the lock. The critical section covers one host API operation or one execution slice, not individual guest instructions.

The executor object itself must outlive all callers. As with any C++ object, destroying the object concurrently with a method invocation remains an owner-side lifetime violation; callers must join or otherwise quiesce users before destruction.

### 2. Mutable runtime access bypassed serialization

The mutable syncRuntime() reference exposed handle tables, pending waits, completion queues, and thread indexes after the accessor returned, so a lock taken only during accessor lookup could not protect the subsequent operation.

Removed that accessor and added withSyncRuntime(callback). It holds the executor lock for the complete callback and rejects reference/pointer return types so borrowed runtime storage cannot escape through the callback result. The existing read/write operations in the regression suite now use this scoped API.

Added withAddressSpace(callback) for bounded operations on the session-owned guest memory while holding the same lock. The legacy raw pointer escape hatch is explicitly named addressSpaceUnsafe() and documented as requiring external serialization; callers that can overlap stop/reset must use withAddressSpace instead.

The production round-robin scheduler now drains synchronization completions inside withSyncRuntime() and writes wait results through withAddressSpace(), keeping the completion/wakeup transaction serialized against process stop. The JNI guest-memory integration and exclusive-store diagnostic paths also use scoped address-space callbacks rather than retaining a pointer across executor calls. All direct mutable syncRuntime() accessor call sites have been removed.

### 3. Numeric PID was treated as lifecycle authority

The Phase 1.32 manager required only a numeric process ID for start, termination and release. A component that learned another process's PID could attempt to mutate its lifecycle record.

Added move-only GuestProcessToken. GuestProcessManager issues one token for each created process; start, terminate and release require that exact token from that exact manager. Numeric IDs remain available for read-only diagnostics only. GuestProcessExecutor keeps its token private and no longer exposes a mutable process manager reference.

### 4. Shared output-token race across independent managers

Two unrelated managers have independent manager mutexes. If both were passed the same empty output token concurrently, their manager mutexes alone could not protect the token fields.

Added a token-local mutex. Token reads/moves and manager token operations lock the token before the manager, using one consistent lock order. Added a regression with two independent managers racing to create into the same token; exactly one manager must own the result.

## Regression coverage

The native execution smoke suite now includes:

- Foreign-manager attempts to start, terminate, or reclaim a process using another manager's token; all are rejected.
- 16 concurrent contenders creating one process through two different managers into the same output token; exactly one creation succeeds.
- Existing 512-process concurrent creation and 16-way same-token start/terminate/release contention, now using owner tokens.
- Concurrent calls to create, beginLoading and finishLoading on one executor; exactly one call wins each lifecycle transition.
- Eight concurrent guest-thread creations on one executor, followed by concurrent termination and reap, checking adapter, processor-slot, TLS, and session counts.
- Concurrent state/sync-runtime readers and synchronized address-space/sync-runtime callback access racing against multiple reset calls.
- Existing two-executor address-space isolation and 48 parallel independent-executor create/start/stop/reset cycles.
- Existing A64 execution, SVC, synchronization, sparse guest-memory, TLS, and exclusive-monitor tests.

## Device considerations

- The per-executor recursive mutex is taken at public host API boundaries and held across one execution slice or one lifecycle transaction; it is not acquired for every guest instruction.
- The shared manager continues to use a short mutex around registry operations, with a separate token mutex acquired first. This is limited to process ownership/lifecycle and does not cover guest execution or graphics calls.
- Recursive locking is used because the SVC dispatcher can re-enter executor methods. Replacing it with a non-recursive mutex would require redesigning those callback contracts and internal unlocked methods; no evidence currently justifies that added complexity.
- No lock-free structures or atomic PID allocator were introduced; process-ID allocation and registry insertion remain one serialized operation.
- Sparse 4 KiB guest-memory backing, the logical 4 GiB guest address-space limit, and the generic arm64-v8a CPU baseline are preserved.
- No forced CPU affinity, fixed high-frequency policy, device-specific ISA, guest resolution override, or FPS override is added. Native guest resolution/FPS behavior is unchanged.
- No on-device latency, thermal, battery, or frame-rate improvement is claimed. The phase tests correctness/build behavior, not measured phone performance.

## Validation gates

The full workflow must pass:
- Dynarmic A64 execution and exclusive-monitor transaction tests;
- shader compilation and embedded SPIR-V generation;
- complete host-native C++ regression suite;
- Android unit tests and lint;
- main ARM64 APK build and verification;
- isolated ARM64 Dynarmic smoke APK build and verification;
- both APK artifact uploads.

## Boundaries

This phase serializes host calls into a single executor and enforces process-manager mutation ownership. It does not allow simultaneous guest execution on multiple host threads within one executor. The current executor still runs one host execution slice at a time. Raw addressSpaceUnsafe() access requires external serialization, and callers must not destroy an executor while another host thread may be using it.

This does not implement Horizon process capabilities, cross-process handle transfer, cross-process wait authorization, native Switch page tables, or full commercial Switch game compatibility.
