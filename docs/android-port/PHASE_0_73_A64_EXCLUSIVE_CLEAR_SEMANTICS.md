# Phase 0.73: AArch64 exclusive-reservation clear semantics

## Scope

Phase 0.73 extends the pinned Dynarmic A64 execution smoke test to cover explicit reservation clearing. It is a focused continuation of Phase 0.72, not a claim of complete ARMv8 memory-model support.

## Regression coverage

The native instruction-level smoke test now verifies:

- `CLREX` after `LDXR` clears the current processor's reservation; a subsequent `STXR` reports failure and leaves guest memory unchanged.
- A cooperative instruction-budget yield after `LDXR` preserves the reservation (the existing Phase 0.72 regression).
- Calling the adapter's explicit `clearExclusiveState()` between the yielded `LDXR` and `STXR` invalidates that reservation; the store-exclusive fails and memory remains unchanged.
- The existing two-processor ordinary-store test continues to verify conservative global invalidation.

The tests execute AArch64 instructions through the pinned Dynarmic JIT rather than simulating status values in a host-side helper.

## Runtime interpretation

A scheduler slice boundary is not itself an architectural exception and must not silently discard the reservation. In contrast, architectural `CLREX` and explicit processor lifecycle cleanup must clear the reservation. This distinction is now guarded by separate regression cases.

The runtime still conservatively clears all reservations before an ordinary guest store. It does not yet implement reservation-granule overlap tracking. Guest execution is still cooperative and serialized on one host thread, so these tests do not establish correctness under parallel host-thread guest execution.

## Validation boundary

The existing `tests/dynarmic-smoke` CMake/CTest target compiles and runs this expanded test file in CI against the pinned Dynarmic revision. A successful CI run validates the host-side JIT regression only; it does not constitute execution on the Nothing Phone 3a, a complete ARMv8 memory-ordering litmus suite, Horizon synchronization ABI support, or commercial Switch title compatibility.

## Next evidence-led work

Before introducing parallel guest-core execution, add explicit tests for reservation invalidation granularity and host-thread race behavior, then define a guest-memory/monitor synchronization boundary that makes ordinary stores and exclusive operations atomic with respect to each other. Do not replace the conservative global invalidation until the relevant Dynarmic and guest-memory contracts are verified.
