# Phase 1.22 — guest thread exception-frame layout fidelity

## Finding and correction

Atmosphere's 64-bit user-thread startup path places a `KExceptionContext` immediately before `KThread::StackParameters`. Two source comments had stale sizes: the C++ startup comment said `0x130`, and the assembly comment said `0x30`. The authoritative layout is `sizeof(KThread::StackParameters) == 0x140`, with the embedded `KThreadContext` at offset `0x40`. Both comments are corrected to `0x140`.

The first-entry assembly clears `disable_count` at:

```text
SP + EXCEPTION_CONTEXT_SIZE + THREAD_STACK_PARAMETERS_DISABLE_COUNT
   = SP + 0x120 + 0x28
```

## Verified layout

| Field | Offset | Size |
|---|---:|---:|
| x0–x30 | 0x000–0x0F0 | 31 × 8 |
| SP | 0x0F8 | 8 |
| PC | 0x100 | 8 |
| PSR | 0x108 | 4 |
| write | 0x10C | 4 |
| TPIDR_EL0 | 0x110 | 8 |
| reserved | 0x118 | 8 |
| **KExceptionContext total** | — | **0x120** |
| **KThread::StackParameters total** | — | **0x140** |
| disable_count in StackParameters | 0x28 | 2 |
| embedded KThreadContext in StackParameters | 0x40 | 0x100 |

The exception context and stack-parameters block occupy a contiguous startup extent of `0x260` bytes. The new host-side `GuestA64ExceptionContext` mirrors the exact 0x120-byte exception context, with compile-time size, alignment, and offset assertions. Its builder maps GPRs, SP, PC, PSR, and TPIDR_EL0 and explicitly zeros `write` and `reserved`.

## Regression coverage

`testGuestThreadStartupExceptionContextLayout()` checks each register mapping and verifies the serialized byte offsets consumed by the assembly restore sequence, including x18, x30, SP, PC, PSR, and TPIDR_EL0. It also pins the verified StackParameters size and the two assembly-referenced offsets.

## Scope boundary

This is a layout contract and regression test, not an EL1 implementation. The Android executor still starts Dynarmic directly from `A64ThreadState`; it does not allocate a Horizon kernel stack, instantiate kernel-owned pointers in `StackParameters`, call `OnThreadStart()`, restore EL1 exception state, or execute `ERET`. TPIDRRO_EL0 and SIMD/FPU state remain outside `KExceptionContext` and are handled by their respective runtime/context mechanisms. No scheduler or commercial-title compatibility claim is added.

## Source evidence

- `libraries/libmesosphere/include/mesosphere/arch/arm64/kern_k_exception_context.hpp`
- `libraries/libmesosphere/include/mesosphere/arch/arm64/kern_k_thread_context.hpp`
- `libraries/libmesosphere/include/mesosphere/kern_k_thread.hpp`
- `libraries/libmesosphere/include/mesosphere/arch/arm64/kern_assembly_offsets.h`
- `libraries/libmesosphere/source/arch/arm64/kern_k_thread_context.cpp`
- `mesosphere/kernel/source/arch/arm64/kern_k_thread_context_asm.s`
