# Phase 0.70: cooperative guest threads and shared process memory

## Scope

Phase 0.70 extends the existing GuestProcessExecutor from a single guest thread to multiple guest thread records with independent Dynarmic A64 adapters, all referencing one process-owned GuestAddressSpace.

Execution is cooperative and serialized: the host calls runSlice(threadId, budget) for one thread at a time. This is not parallel guest execution, a host worker scheduler, or a reconstruction of Horizon scheduling semantics.

## Validation fixture

One process address space maps:
- A writer thread's RX code.
- A reader thread's RX code.
- An independent thread's RX code.
- A shared RW data region.

The writer stores 42 to the shared region. The reader, run in a later cooperative slice, loads the same value. A third thread independently computes 7. Each thread starts with a distinct X19 value to verify saved register contexts do not leak between threads.

## Lifecycle coverage

The test verifies:
- Three distinct thread IDs can be created in one Ready process.
- Thread ID zero and duplicate IDs are rejected.
- Each thread has an independent CPU/JIT context.
- Cooperative slices can be interleaved deterministically.
- Guest writes made by one thread are visible to another through the shared process address space.
- A thread can be explicitly terminated only while quiescent; its JIT adapter is destroyed without releasing process memory.
- All terminated threads leave zero live threads; process stop and reset release process-owned memory and thread records.

## On-device diagnostic

The app exposes RUN COOPERATIVE GUEST THREAD TEST · 3 THREADS. It reports writer/reader values, context isolation, termination and process cleanup.

## Limitations

This milestone does not implement simultaneous/parallel execution, preemptive scheduling, guest synchronization primitives, atomics/exclusive monitor semantics across threads, Horizon thread creation/exit SVCs, priorities, wait queues, IPC, or a Horizon scheduler. SVC #0 remains only a diagnostic slice boundary. The shared memory test is a controlled in-process runtime fixture, not a commercial game or Switch compatibility test.
