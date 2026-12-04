# Phase 0.57C — Dynarmic A64 adapter boundary

## Goal

Create a narrow, isolated adapter between the pinned Dynarmic A64 JIT and a future Horizon guest-process runtime. This phase establishes callback routing, explicit exits, per-thread architectural state transfer, code-cache invalidation entry points, and bounded guest-tick slices. It does not attach the backend to MainActivity, JNI game launch, the Vulkan renderer, or Atmosphère's kernel scheduler.

## Source evidence used

The implementation follows the pinned Dynarmic API at commit `a46601580d5512d324104f985b5f0209dc980ddc`:

- `Dynarmic::A64::UserCallbacks` exposes memory read/write callbacks, `CallSVC`, `ExceptionRaised`, `AddTicks`, `GetTicksRemaining`, and `GetCNTPCT`.
- `MemoryReadCode` may return `std::nullopt` to represent a code-fetch protection fault.
- `UserConfig::check_halt_on_memory_access` allows a callback-requested halt to be observed after data memory accesses.
- `Jit` exposes `Run`, architectural register/vector accessors, `InvalidateCacheRange`, `ClearExclusiveState`, and `HaltExecution`.

## Added components

- `guest_cpu_adapter_contract.h`: host-testable exit records, bounded tick accounting, and value-owned A64 thread context.
- `dynarmic_a64_adapter.h/.cpp`: pinned Dynarmic callback implementation.
- `guest_cpu_adapter_contract_test.cpp`: tests tick-budget overflow/saturation, independent thread-state storage, and typed SVC/memory-fault exits.
- Both Android CI workflows compile the adapter into the isolated `peanuts_dynarmic_a64` static target and run the host contract test.

## Adapter behavior

- Guest memory is delegated to a `GuestAddressSpace` interface. That implementation must validate guest address ranges, permissions, and mapping lifetime; this adapter does not create a process address space.
- Code fetch failure returns `nullopt` and records a memory-fault exit. Data access failures record a memory-fault exit and request a JIT halt; `check_halt_on_memory_access` is enabled.
- All scalar/vector memory callback transfers explicitly encode/decode little-endian bytes and do not assume host pointer aliasing.
- SVC and Dynarmic exception callbacks stop the current slice and return typed exit records. The Horizon SVC dispatcher is not implemented here.
- Exclusive write callbacks intentionally return an explicit unsupported-exclusive exit. They do not pretend to provide atomic semantics. A correct per-process/per-core exclusive monitor is a later requirement.
- Interpreter fallback intentionally exits as unsupported; no interpreter is fabricated.
- Slice budgets are explicit guest tick counts. No Android refresh-rate or wall-clock timing is used. The contract tests cover saturation and integer-overflow boundaries.

- The virtual counter returned by `GetCNTPCT` advances by accumulated guest ticks across slices and saturates rather than wrapping. Its guest frequency still requires a title/firmware-backed timer configuration; this adapter does not claim cycle-accurate Horizon timer behavior.
- Architectural state transfer covers PC, SP, PSTATE, X0-X30, Q0-Q31, FPCR, FPSR, TPIDR_EL0, and TPIDRRO_EL0. Each adapter owns its JIT instance and TLS storage.
- Guest code writes must be followed by the owning memory manager's explicit `invalidateCode(address, size)` call. This phase does not infer executable mappings or perform guest page-table/TLB management.

## Important limits

- The adapter is compiled for Android `arm64-v8a`; host CI tests only the independent contract layer. No A64 guest instruction program is executed by these host tests.
- No Horizon process loader, address-space manager, SVC implementation, scheduler, kernel objects, interrupt delivery, or guest synchronization is provided.
- Exclusive/atomic memory operations are intentionally unsupported and must be implemented before general guest workloads.
- This is not a functioning Switch CPU runtime and does not imply game compatibility or performance.
- The adapter remains isolated from `peanuts_vulkan` and the APK JNI runtime.

## Validation gate

Require both Android workflows to pass on the exact commit, including the ARM64 build of `dynarmic_a64_adapter.cpp`, plus the host contract test. Inspect the Android CMake log to ensure the new adapter translation unit is compiled. Passing this gate validates build integration and the contract tests, not live A64 execution. Next work should implement and test a bounded guest address-space implementation and a dedicated ARM64 execution smoke test before any Horizon process integration.
