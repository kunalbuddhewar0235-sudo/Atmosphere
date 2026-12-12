# Phase 1.32 — Concurrent process lifecycle stress and race verification

## Scope

Validate the shared process identity manager under concurrent creation, state transitions, and reclamation, then exercise multiple independent GuestProcessExecutor instances concurrently against one manager. This phase remains host-side lifecycle work: each executor retains private guest memory, synchronization runtime, handle table, thread bookkeeping, SVC registry, and execution resources.

## Bug found and corrected

The Phase 1.31 release guard rejected Running records but still allowed a Created record to be reclaimed. Created is not terminal: an executor may still be binding the process ID to its address space and installing private runtime state. Premature release could make a live executor's process identity disappear from the shared registry before startup.

GuestProcessManager::releaseProcess() now accepts only State::Exited. Both Created and Running records are retained. This also makes record reclamation's precondition explicit and independently enforceable under the manager mutex.

## Concurrency coverage added

The native Dynarmic A64 execution smoke suite now includes:

- 8 concurrent workers creating 64 process records each through one shared manager, with state checks and uniqueness verification across all 512 IDs.
- A negative reclamation check proving Created records cannot be released.
- Concurrent lifecycle processing across all created records, verifying Created -> Running -> Exited -> reclaimed, while confirming Running records cannot be reclaimed.
- 16-way contention on one process ID for each lifecycle transition. Exactly one caller may win startup, exactly one may win termination, and exactly one may reclaim the Exited record.
- 4 independent executor workers performing 12 create, load/start, stop, and reset cycles each against one shared manager. Every process gets a unique ID and the manager registry is empty after all executors finish.
- Independent address-space and synchronization ownership remains verified by the Phase 1.31 isolation regression.

The stress test uses independent per-worker result storage and shared atomics only for test coordination; it does not introduce shared mutable guest memory or cross-process handle tables.

## Synchronization and device considerations

- The process registry continues to use one mutex for map and lifecycle mutations, keeping each state transition linearizable.
- State queries take the same mutex, so callers observe a coherent state rather than racing unordered_map mutations.
- No manager lock is held during guest instruction execution, guest-memory reads/writes, shader work, or Vulkan calls.
- No atomic PID allocator was introduced: ID allocation and registry insertion must remain one serialized operation, and an extra atomic would not remove the map's write lock.
- The lock scope remains short and limited to manager bookkeeping. This is preferable to a more complex reader/writer or lock-free design without profiling evidence on the target phone.
- Sparse 4 KiB guest-memory backing and the generic arm64-v8a CPU baseline from Phase 1.30 remain unchanged. The logical 4 GiB guest mapping allowance is not a 4 GiB physical-memory reservation.
- No FPS override, resolution change, CPU affinity pinning, or device-specific ISA target is added.
- No on-device latency, thermal, battery, or frame-rate improvement is claimed; these changes are correctness and stress validation.

## Validation gates

The full GitHub workflow must pass all of the following before the phase is considered complete:

- Dynarmic A64 execution and exclusive-monitor tests, including the new manager race tests.
- Shader compilation and SPIR-V generation.
- Full host-native C++ regression suite.
- Android unit tests and lint.
- Main native ARM64 APK build and verification.
- Isolated Android ARM64 Dynarmic device-smoke APK build and verification.
- Upload of both APK artifacts.

## Boundaries

This validates concurrency of separate executor instances sharing a host process identity manager. It does not make one GuestProcessExecutor safe for simultaneous calls from multiple host threads. A future host scheduler must serialize access to an individual executor or add a separately designed per-executor synchronization contract. It does not yet implement Horizon kernel process capabilities, process-shared guest handles, cross-process wait authorization, or full Switch game compatibility.
