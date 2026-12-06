# Phase 0.72: AArch64 exclusive monitor integration

## Pinned Dynarmic evidence

The Android CMake build pins Azahar Dynarmic at commit `a46601580d5512d324104f985b5f0209dc980ddc`. The exact pinned source was inspected:
- `src/dynarmic/interface/exclusive_monitor.h`: `Dynarmic::ExclusiveMonitor` is constructed with a processor count; each processor requires a unique ID. `ReadAndMark` records the exclusive address and value for a processor. `DoExclusiveOperation` checks/clears that processor's reservation and runs the callback under the monitor lock. `Clear` and `ClearProcessor` expose reservation cleanup.
- `src/dynarmic/interface/A64/config.h`: `UserConfig` accepts `global_monitor` and `processor_id`; the exclusive-write callbacks are size-specific and may be unaligned. The default `fastmem_exclusive_access` is false, so this runtime uses callback-backed exclusive writes.
- `src/dynarmic/backend/x64/a64_emit_x64_memory.cpp`: the pinned JIT routes exclusive writes through the corresponding `MemoryWriteExclusive*` callback when callback-backed exclusive access is selected.

The runtime now supplies the pinned monitor instead of rejecting all exclusive writes. The callback validates the current guest-memory value against Dynarmic's expected value before committing the new value; invalid guest memory accesses are reported as memory faults, while a reservation/value mismatch returns an ordinary exclusive-store failure.

## Implemented

- One process-owned `Dynarmic::ExclusiveMonitor` shared by guest-thread JIT instances.
- A unique Dynarmic processor ID per guest thread (64 processor slots per process).
- Processor-local reservation state persists across cooperative guest slices because each guest thread owns a stable JIT/processor slot.
- Thread termination clears that processor's exclusive state; process reset destroys JITs before the monitor.
- 8/16/32/64/128-bit exclusive write callbacks validate expected values and write guest memory.
- Ordinary guest stores conservatively call `ExclusiveMonitor::Clear()` before writing. This invalidates all outstanding reservations rather than modeling exact reservation-granule invalidation. It is safe but can cause extra failed STXR operations.
- A native regression test exercises LDAXR/STLXR across slice boundaries, invalidation by a second guest core's ordinary STR, failed STLXR status, and a subsequent successful STLXR.
- An Android JNI diagnostic exercises the same two-core scenario using the production guest process executor.

## AArch64 architectural context

Arm's AArch64 synchronization documentation describes LDXR/STXR as exclusive load/store pairs mediated by an exclusive monitor. A successful STXR stores and returns status zero; a failed attempt leaves memory unchanged and returns nonzero. LDAXR/STLXR add acquire/release ordering semantics. The current diagnostic executes the LDAXR/STLXR instruction pair through Dynarmic, but it does not yet validate all memory-ordering outcomes or multi-host-thread races.

## Limitations

- Guest execution remains serialized/cooperative on one host thread. There is no parallel guest-core execution.
- Ordinary stores invalidate all reservations globally, not only overlapping reservation granules.
- The diagnostic does not yet cover every byte/halfword/word/doubleword/pair exclusive encoding, acquire/release ordering litmus tests, CLREX edge cases, exception/context-switch semantics, or reservation granule configuration.
- No complete ARMv8 memory model, cache-coherency/shareability model, Horizon scheduler, Horizon synchronization SVC/ABI, or commercial Switch game support is claimed.
