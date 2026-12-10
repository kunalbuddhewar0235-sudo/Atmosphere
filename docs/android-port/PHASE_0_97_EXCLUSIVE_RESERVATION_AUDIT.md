> Historical note: this phase recorded the pinned Dynarmic exact-address monitor behavior. The Switch-targeted Cortex-A57 64-byte reservation granule is covered by Phase 0.99; do not interpret this earlier phase's distinct-address case as validation of Cortex-A57 reservation-granule fidelity.

# Phase 0.97 — Reservation competition, slot reuse and atomic compare/write

## Purpose

Extend Phase 0.96 with regression evidence for the pinned Dynarmic monitor and the guest address-space compare/write primitive. This phase does not alter the selected reservation granule or assert Horizon ABI equivalence.

## Pinned dependency facts

The application pins `azahar-emu/dynarmic` at `a46601580d5512d324104f985b5f0209dc980ddc`.

The inspected implementation in `src/dynarmic/interface/exclusive_monitor.h` and `src/dynarmic/backend/arm64/exclusive_monitor.cpp` uses an all-ones reservation-address mask. `ReadAndMark` records the exact address. `DoExclusiveOperation` requires an exact matching address and clears all processor entries that match that exact address before invoking its callback. This is the behavior tested here, not a claim that it matches Horizon's reservation granule.

Phase 0.96 added a project patch that makes an ordinary guest store clear all monitor entries and commit its address-space write under one monitor lock. That deliberately over-invalidates other reservations to avoid a stale successful STXR while the backend lacks evidence for more precise invalidation.

## Added regression coverage

### Two-processor reservation competition

Two real Dynarmic A64 JIT adapters share one monitor. Both execute LDXR at the same exact guest address and yield at a block boundary. The first STXR succeeds; the second must fail because the pinned monitor consumes matching reservations. The same fixture then reserves two different exact addresses and checks that both stores succeed under the pinned backend's exact-address behavior.

### Conservative invalidation across distinct addresses

One adapter reserves address A. A second adapter performs an ordinary STR to distinct address B. The first adapter's later STXR must fail because the Phase 0.96 transaction intentionally clears every monitor reservation. The test documents this as conservative implementation behavior, not architectural granule precision.

### Processor slot reuse

A guest thread reserves memory, yields, and is terminated. The executor must clear its JIT-local exclusive state and monitor processor entry before releasing the processor slot. A new guest thread then reuses that slot and attempts STXR without LDXR; the store must fail and backing memory must remain unchanged.

### Address-space compare/write width matrix

The host-native mapped-address-space regression now races two writers against the same expected value at widths 1, 2, 4, 8 and 16 bytes. For each width, exactly one compare/write can exchange the expected value; the other must report a mismatch. This exercises the complete width accepted by `MappedGuestAddressSpace::compareWrite`.

## Scope

- These are host-side regression tests using the pinned Dynarmic A64 backend and the current mapped address-space implementation.
- The exact-address monitor behavior is a pinned-library fact; the actual Horizon 23.5.0 reservation granule remains unverified here.
- Ordinary stores continue to invalidate all reservations, including reservations to unrelated addresses. This is safe but more conservative than precise per-granule invalidation.
- Parallel guest execution remains disabled. The executor is still a synchronous single-host-thread scheduler.
- This work does not add Horizon cache maintenance, memory ordering/barrier emulation, page-table behavior, kernel scheduling, or real commercial game execution.
- A passing host test does not establish on-device guest concurrency or Switch compatibility.
