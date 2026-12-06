# Phase 0.67: ELF process lifecycle and isolation

## Scope

Phase 0.67 adds repeated static ELF64/AArch64 ET_EXEC load/execute/stop/reset validation. It deliberately reuses the existing loader and synchronous GuestProcessExecutor; it does not introduce a Horizon scheduler or claim production process isolation semantics beyond the current host-side guest address-space abstraction.

## Host regression

The real Dynarmic A64 smoke executable now links the static ELF loader and runs 32 sequential process cycles. Each cycle:
- Builds a distinct tiny static AArch64 ELF fixture with a cycle-specific X0 result.
- Creates a fresh MappedGuestAddressSpace and loads one PT_LOAD segment plus the non-executable guest stack.
- Creates a process, initializes a thread, executes to the diagnostic SVC #0 boundary, and verifies X0/PC.
- Requests stop, resets the executor, and verifies Empty state, no retained address space, no thread records, and no prior thread lookup.

Cycle-specific X0 values help detect stale register state; fresh address spaces and reset checks exercise lifecycle cleanup.

## Device diagnostic

The main Android app retains the last successfully selected ELF bytes and exposes a 10-cycle lifecycle button. The JNI routine creates a fresh address space and GuestProcessExecutor for each cycle, validates memory accounting, executes the selected ELF, verifies a stable X0 result, explicitly stops and resets each process, and verifies reset state before proceeding. The UI reports requested/completed cycles and first/last X0 values.

## Limits

The test ELF must remain within the existing static ET_EXEC loader contract. SVC #0 is a diagnostic boundary, not a Horizon process-exit ABI. These tests do not implement Horizon scheduling, IPC/SVC services, dynamic linking, PIE/ET_DYN, NRO/NSO, GPU address spaces, or commercial Switch game loading. Host CI is not device evidence; the new 10-cycle button must be run on the Nothing Phone 3a to establish device-side results.
