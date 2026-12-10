# Phase 0.99 — Tegra X1 Cortex-A57 exclusive reservation granule

## Evidence and defect corrected

The Switch guest CPU target is Cortex-A57. Arm's Cortex-A57 MPCore Technical Reference Manual (DDI 0488D), CTR_EL0, documents ERG bits [23:20] as 0x4: 16 words. A word is four bytes, so the reported exclusives reservation granule is 64 bytes.

Arm's A64 synchronization guidance explains that locations within the same ERG are indistinguishable to the exclusive monitors for reservation purposes. A successful exclusive store can therefore invalidate another processor's reservation to a different address in the same granule.

The pinned Azahar Dynarmic revision a46601580d5512d324104f985b5f0209dc980ddc exposed a mismatch: its default RESERVATION_GRANULE_MASK was all ones, so it compared exact addresses even though its A64 ctr_el0 default advertises ERG=4. The prior Phase 0.97 test used 0x3000 and 0x3008 as independent reservations; those addresses are within one 64-byte granule and therefore were not a valid independence test for the Switch Cortex-A57 target.

## Implementation

The shared CMake patch helper now applies two idempotent patches to the pinned Dynarmic source:

1. Set the reservation address mask to 0xFFFFFFFFFFFFFFC0, grouping guest addresses into aligned 64-byte granules.
2. Retain the Phase 0.96 monitor-lock transaction that clears reservations and commits ordinary guest stores under one monitor lock.

The mapping remains deliberately conservative for ordinary stores: all reservations are cleared even when the store is in a different granule. This avoids stale successful exclusive stores while alias and precise invalidation semantics remain unimplemented.

## Regression coverage

Both the host Dynarmic A64 smoke test and the Android device diagnostic now execute real LDXR/STXR guest instructions and verify:

- Two cores reserving the same exact address: the first STXR succeeds and the second fails.
- Two cores reserving different addresses within the same 64-byte granule: the first STXR succeeds and invalidates the second reservation.
- Two cores reserving addresses in separate 64-byte granules: both STXR operations can succeed under the pinned monitor model.
- An ordinary store in a different 64-byte granule still clears reservations globally under the current conservative policy.
- Processor-slot cleanup/reuse and 1/2/4/8/16-byte host compare/write races continue to pass.

The Android audit reports the actual check count and explicitly reports the 64-byte guest granule. The host CTest regression runs against the same pinned Dynarmic revision and shared patch helper.

## Boundaries and remaining work

- The mask is based on the Switch-targeted Cortex-A57 ERG value, not on the Nothing Phone host CPU's reservation granule.
- The current guest address space does not model virtual-to-physical aliases; two aliases to the same physical granule are not yet proven to interact correctly.
- Ordinary stores still invalidate all reservations, including unrelated granules. This is safe but may cause extra STXR failures.
- This phase does not implement DMB/DSB/ISB litmus semantics, cache maintenance, full ARMv8 memory ordering, Horizon SVC synchronization/wait queues, Horizon scheduling, or parallel guest execution.
- **Device validation (10 December 2026): PASS — 80/80 checks** on the Nothing Phone 3a. The on-device result covered the 64-byte Cortex-A57 ERG, same-granule conflicts, separate-granule independence, conservative global invalidation, processor-slot cleanup and compare-write widths.
- **CI validation:** unified runtime workflow #617 passed, including Dynarmic host tests, full native regressions, Android unit tests/lint, ARM64 APK build and isolated ARM64 CPU smoke APK.
- No commercial Switch game compatibility is implied.

## References

- Arm, Cortex-A57 MPCore Processor Technical Reference Manual, ARM DDI 0488D, CTR_EL0 / ERG: https://documentation-service.arm.com/static/5e906b3d8259fe2368e2aa8a
- Arm, Learn the architecture — Implementation Software Synchronization Primitives in A64, section 3.2.3, Exclusive reservation granule: https://documentation-service.arm.com/static/68c223238a337a2bc6645c0a
- Azahar Dynarmic pinned source, exclusive_monitor.h and interface/A64/config.h: https://github.com/azahar-emu/dynarmic/tree/a46601580d5512d324104f985b5f0209dc980ddc
