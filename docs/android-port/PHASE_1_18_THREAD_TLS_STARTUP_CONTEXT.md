# Phase 1.18 — Thread-local region and AArch64 startup context

## Source-grounded findings

Atmosphère's ARM64 `ThreadLocalRegion` is exactly `0x200` bytes. The
layout in `libraries/libvapours/include/vapours/svc/arch/arm64/svc_thread_local_region.hpp`
places `disable_count` at `0x100`, `interrupt_flag` at `0x102`,
`cache_maintenance_flag` at `0x104`, `thread_cpu_time` at `0x108`,
and `thread_handle` at `0x110`. User code retrieves this region through
`TPIDRRO_EL0` (`GetThreadLocalRegion()`).

`KProcess::CreateThreadLocalRegion` packs eight 0x200-byte regions into a
4 KiB page, zeroes a region for a newly initialized thread, and frees a page
when all eight slots become free. `KThread::Initialize` creates the TLR for
user threads; `CreateThread` subsequently stores the created handle into the
region. `KThread::Finalize` releases the TLR.

The current Dynarmic adapter already saves/restores TPIDRRO_EL0 per context.
The process executor previously left the register at its caller-supplied value
and created no guest-visible per-thread TLR, so guest reads from the
TPIDRRO_EL0-based thread-local API would fail or resolve unrelated memory.

## Changes

- Added fail-closed optional TLR allocate/release hooks to `GuestAddressSpace`.
- Added a host-side allocator to `MappedGuestAddressSpace` that reserves
  non-overlapping 4 KiB backing pages in a deterministic high 39-bit guest VA
  arena, packs eight 0x200-byte regions per page, clears regions on both
  allocation and reuse, and releases the backing page after its final slot.
- Generic `unmap`/`protect` cannot invalidate allocator-owned TLR pages.
- `GuestProcessExecutor` allocates a TLR for each initialized user thread,
  sets that thread's TPIDRRO_EL0, writes its 32-bit handle at offset 0x110,
  and releases the region when the thread's execution resources retire or
  when the process enters terminal cleanup.
- Rollback now covers the TLR mapping/index along with the JIT, processor slot,
  session record and process-owned synchronization object.
- Added allocator tests for eight-slot packing, reuse zeroing, duplicate/invalid
  release rejection, collision avoidance, page reclamation and budget failure.
- Added production executor tests that verify TLR/handle pairing and an
  instruction-level MRS TPIDRRO_EL0 + LDR thread-handle check in Dynarmic.

## Explicit limitations

This is a deterministic Android host-runtime TLR backing allocator, not a
reconstruction of Horizon's KProcess page-table placement, ASLR policy,
physical-page allocation, kernel thread-local-page trees, or synchronization
locking. It does not allocate the process-local region, shadow stacks, or the
kernel/user exception-frame startup trampoline. TPIDR_EL0 is preserved as a
separate register and is not aliased to TPIDRRO_EL0. The initial guest context
continues to start at the requested entry PC with argument in X0, aligned SP,
zeroed remaining general registers, and inherited FPCR/FPSR. Atmosphère's
randomized X18 CFI value and exact context-switch startup path remain separate
verified work. No commercial title compatibility is claimed.

## Acceptance

Require the complete CI workflow: Dynarmic integration tests, shader/SPIR-V,
full host-native C++ tests, Android unit tests/lint/ARM64 APK, isolated CPU
smoke APK, APK verification and both artifact uploads.
