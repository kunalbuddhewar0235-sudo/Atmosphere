# Phase 1.20 — Guest AArch64 X18 CFI startup state

## Source-grounded behavior

Atmosphère's `KThreadContext::Initialize` builds a zeroed AArch64 user
exception context, places the requested entry point in PC and argument in X0,
sets the 64-bit user PSTATE to zero, aligns user SP down to 16 bytes, and sets
X18 to `KSystemControl::GenerateRandomU64() | 1`. The ARM64
`UserModeThreadStarter` later restores the exception context's general
registers before returning to EL0. The relevant implementation is in
`libraries/libmesosphere/source/arch/arm64/kern_k_thread_context.cpp` and
`mesosphere/kernel/source/arch/arm64/kern_k_thread_context_asm.s`.

## Changes

- Added `guest_thread_cfi.h` with an operating-system cryptographic random
  source backed by `/dev/urandom`.
- The helper forces bit zero on, matching Atmosphère's X18 CFI-value contract.
  It supports an injected provider so deterministic and entropy-failure paths
  can be tested without weakening production randomness.
- New 64-bit guest threads receive their own X18 value in
  `GuestProcessExecutor::createGuestThread`.
- Entropy failure is fail-closed: no thread record or handle is published and
  creation returns the existing `OutOfResource` outcome. There is no
  predictable fallback.
- Extended the production Dynarmic guest-thread test to check per-thread
  odd X18 values, execute guest `STR X18` into each thread's TLS region, and
  verify the saved register and guest-visible value survive execution.
- Added deterministic tests for bit forcing, provider failure, null provider rejection, and executor-level failure rollback.

## Validation and limits

The unified CI workflow must pass its Dynarmic A64 execution tests, complete
host-native C++ regressions, Android unit tests/lint, ARM64 APK verification,
and CPU smoke APK generation.

This closes the X18 initial-register-value gap for newly created 64-bit guest
threads. It does **not** implement the complete Horizon exception-context
stack frame, kernel-mode `UserModeThreadStarter` trampoline, EL0 return,
scheduler/context-switch path, process CFI policy, or Atmosphère's DRBG seed,
reseed, and locking implementation. The Android host runtime uses the OS
random device rather than claiming byte-for-byte equivalence with Horizon's
kernel DRBG. No commercial title compatibility is claimed.
