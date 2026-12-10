# Phase 0.97 — Android Exclusive Reservation Audit

## Purpose

Expose Phase 0.97 reservation regression coverage as an Android device diagnostic, positioned beside the Phase 0.94 SVC/process audit. The button invokes a dedicated JNI function linked into the ARM64 app.

## Device checks

1. Two Dynarmic A64 adapters share one pinned `Dynarmic::ExclusiveMonitor`. LDXR/STXR on the same exact guest virtual address produce one successful store and one failed store.
2. Reservations at distinct exact guest virtual addresses remain independent under the pinned Dynarmic monitor behavior.
3. An ordinary store to a different guest address conservatively invalidates the outstanding reservation, matching the current all-reservations invalidation policy.
4. Terminating a guest thread releases its processor slot and exclusive state; a subsequent thread reuses the slot without inheriting the old reservation.
5. Competing address-space compare/write operations have exactly one winner for each tested width: 1, 2, 4, 8 and 16 bytes.

## Interpretation and limits

The first four checks execute controlled guest A64 instruction slices through the pinned Dynarmic adapter. The compare/write tests exercise the mapped host guest-address-space primitive used by the adapter; they are not separate Horizon synchronization emulation. CI retains the Phase 0.96 monitor-lock/store-commit regression test for the controlled store/LDXR interleaving.

These results do **not** establish Horizon reservation granules or invalidation rules, full ARM memory-ordering/barrier semantics, cache-maintenance behavior, Horizon scheduling, parallel guest execution, Tegra GPU memory semantics, or commercial Switch game compatibility. The current conservative invalidation policy remains unchanged, and parallel guest execution remains disabled pending source-backed Horizon evidence.

## UI

Button: `PHASE 0.97 · RUN EXCLUSIVE RESERVATION AUDIT`.

The device result reports actual check counts and major coverage flags. A pass applies only to the bounded checks listed above on the Android device running the APK.
