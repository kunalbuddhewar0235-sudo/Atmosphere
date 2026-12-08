# Phase 0.74: Exclusive-store memory transaction boundary

## Pinned Dynarmic contract

The Android and host smoke targets pin Azahar Dynarmic at `a46601580d5512d324104f985b5f0209dc980ddc`.

Inspection of that exact revision establishes:

- `ExclusiveMonitor::ReadAndMark` acquires the monitor lock, records the processor reservation address, invokes the supplied read callback while still holding the lock, stores the returned value, then unlocks.
- `ExclusiveMonitor::DoExclusiveOperation` checks and clears matching reservations under the monitor lock and invokes the supplied exclusive-write callback before releasing that lock.
- The pinned `RESERVATION_GRANULE_MASK` is all ones, so this implementation compares the full supplied address; it does not round addresses to a larger reservation-granule boundary in this class.
- `UserConfig::ctr_el0` documents bits 23:20 as the log2 exclusive reservation granule in words. The default `0x8444c004` advertises field value 4. The relationship between this advertised value and the exact-address monitor behavior must be resolved before claiming reservation-granule fidelity.
- Callback-backed exclusive writes are selected because `fastmem_exclusive_access` remains false. The pinned config itself warns that the x64 fastmem exclusive path may not provide fully accurate emulation.

## Implemented transaction improvement

The guest address-space interface now provides `compareWrite` for up to 16 bytes. `MappedGuestAddressSpace` implements it under one exclusive address-space mutex:

1. Validate guest write permission for the entire range; STXR is a store and must not require guest read permission.
2. Read backing bytes internally while holding the mutex (this comparison is not a guest-visible load).
3. Compare all bytes against the expected exclusive value.
4. Write the desired bytes before releasing the same mutex, only on a match.

All five Dynarmic exclusive-write callbacks (8/16/32/64/128-bit) use this operation. A mismatch returns ordinary exclusive-store failure; an invalid range becomes a guest memory fault. No separate unlocked read-then-write window remains inside an individual exclusive callback.

The mapped-memory regression test also launches two host threads attempting to replace the same expected value. Exactly one compare-write may succeed. Mismatch and invalid-range behavior are covered separately.

## Important remaining synchronization limitation

This does **not** yet make the complete exclusive-monitor and ordinary-store protocol linearizable across concurrently executing guest cores.

The ordinary write callbacks currently call `globalMonitor_->Clear()` and then perform `memory_.write()` as separate operations. The monitor lock is released before the address-space write lock is acquired. A concurrent exclusive load can therefore interleave between invalidation and the ordinary write. A complete fix needs a single documented lock/order protocol spanning monitor reservation updates and every guest memory mutation; it must avoid lock inversion with Dynarmic's monitor callbacks.

Do not enable parallel guest-core execution on the basis of this phase. The runtime remains serialized/cooperative. Conservative global invalidation remains in place.

## Validation boundary

CI must compile and run both the mapped guest address-space test and the pinned Dynarmic A64 smoke suite. Passing those tests establishes atomic compare-write within the mapped address-space implementation and preserves the existing A64 instruction regressions. It does not establish architectural reservation-granule behavior, host-parallel guest execution, the complete ARMv8 memory model, Horizon synchronization services, or commercial Switch title compatibility.

## Next investigation

Resolve the monitor granule discrepancy using ARM architectural evidence and pinned Dynarmic behavior. Then design and stress-test a process-wide synchronization primitive with a consistent lock order for exclusive loads, exclusive stores, ordinary stores, unmap/protect, and thread teardown. Only after those tests pass should parallel guest-core execution be considered.
