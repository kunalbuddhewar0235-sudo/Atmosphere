# Phase 1.21 — Guest thread entry and stack normalization

## Source-grounded behavior

Atmosphère's ARM64 `KThreadContext::Initialize` aligns both kernel and user
stack pointers down to 16-byte boundaries before constructing a thread context.
For a 64-bit user thread, `SetupStackForUserModeThreadStarter` clears bit zero
from the requested entry PC, stores the argument in X0, initializes the
exception context, sets PSTATE to zero, and uses the aligned user SP. This is
visible in `libraries/libmesosphere/source/arch/arm64/kern_k_thread_context.cpp`.

## Changes

- Normalize a new 64-bit guest thread's PC with `entryPoint & ~1`.
- Normalize its user SP with `stackPointer & ~0xF`.
- Preserve the existing argument, X18 CFI, TLS, FPCR/FPSR and register setup.
- Extend the guest startup integration test to pass an entry with bit zero set
  and a misaligned stack pointer, then assert the normalized PC and SP.
- Extend the 256-cycle guest TLS/CFI execution stress test to use deliberately
  non-normalized entry and stack values on every child creation.

## Validation and limits

The unified CI workflow must pass the Dynarmic execution suite, full host-native
C++ regression suite, Android unit tests/lint, ARM64 APK verification and CPU
smoke APK generation.

This phase matches the PC-bit and user-stack alignment operations in
Atmosphère's 64-bit thread-context setup. It does not implement the kernel
stack allocation, the 0x120-byte `KExceptionContext` frame, the 0x30-byte
thread stack parameters, the `UserModeThreadStarter` assembly sequence, EL0
exception return, or Horizon scheduling. Those remain separate evidence and
implementation gates. No commercial title compatibility is claimed.
