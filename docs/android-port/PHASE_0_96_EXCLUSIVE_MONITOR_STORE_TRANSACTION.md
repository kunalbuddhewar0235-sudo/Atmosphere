# Phase 0.96 — Exclusive-monitor / ordinary-store transaction

## Result

Implemented an explicit transaction boundary for ordinary guest stores in the Android Dynarmic A64 adapter. The main Android app, isolated CPU-smoke Android APK, and host execution smoke build all apply the same small patch to the pinned Dynarmic dependency. CI/device validation is pending for this commit.

## Verified dependency behavior

The project pins `azahar-emu/dynarmic` at `a46601580d5512d324104f985b5f0209dc980ddc`.

At that exact source revision:

- `ExclusiveMonitor::ReadAndMark` acquires the monitor lock, records the processor's reservation address, invokes the guest-memory read callback, stores the returned reservation value, and then unlocks.
- `ExclusiveMonitor::DoExclusiveOperation` checks and clears the matching reservations, invokes the exclusive-store callback while the monitor lock remains held, and unlocks after the callback returns.
- The existing ordinary-store adapter callbacks previously called `ExclusiveMonitor::Clear()`, which released the monitor lock, and only then called `GuestAddressSpace::write()`. A competing exclusive load could therefore enter between monitor invalidation and the guest-memory write.

The pinned implementation's reservation-address mask is all bits set. This phase does not infer a 16-byte reservation granule from `CTR_EL0` documentation or claim that the pinned implementation models one. The adapter retains its existing conservative `Clear()` behavior: every ordinary guest store invalidates all Dynarmic reservations.

## Change

A narrowly scoped patch adds `ExclusiveMonitor::ClearAndPerformOperation(callback)`. It clears every reservation and runs the callback before releasing the existing monitor lock. The callback has exception-safe unlock handling.

All five ordinary A64 write callbacks (8, 16, 32, 64 and 128 bits) now use this operation around `GuestAddressSpace::write()`.

This preserves the lock order already used by Dynarmic exclusive accesses:

`ExclusiveMonitor lock → GuestAddressSpace lock`

No address-space operation acquires the monitor lock in the reverse order. The patch is applied idempotently from a shared CMake helper in all three independent Dynarmic FetchContent builds (main app, isolated CPU-smoke APK, and host execution smoke test), and fails configuration if the pinned source no longer matches the expected patch context.

## Regression coverage

The real Dynarmic A64 host smoke target now runs a two-JIT interleaving test:

1. Adapter 0 executes an ordinary `STR`; its guest-memory write is deliberately paused inside the write callback.
2. Adapter 1 attempts `LDXR` against that same guest address.
3. The test verifies that adapter 1's read callback does not execute while adapter 0 still holds the monitor transaction.
4. After the write is released, adapter 1 loads the committed new value, then executes `STXR` successfully against that value.

The test would expose the old split operation: the second adapter could reach the read callback before the paused write commits and would observe the old value.

Existing integration tests continue to cover exclusive-store failure after an intervening ordinary store, success across a guest-slice boundary, architectural `CLREX`, and explicit per-adapter reservation cleanup.

## Scope and remaining gates

- This fixes monitor/store atomicity for the pinned Dynarmic monitor and these adapter callbacks; it is not evidence of Horizon exclusives ABI equivalence.
- The executor remains a synchronous, single-host-thread executor. Parallel guest execution is still disabled.
- This does not add scheduler queues, guest thread preemption, affinity, core migration, synchronization-object wait queues, or Horizon cache/coherency semantics.
- No Switch game compatibility is implied.
- The new regression is host-side; device execution of the app and the existing on-device diagnostics must still be checked after CI.
