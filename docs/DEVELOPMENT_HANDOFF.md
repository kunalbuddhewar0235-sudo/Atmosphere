# Peanut Atmosphere development handoff

**Updated:** 2026-12-21
**Target:** Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, ARM64
**Integration branch:** `android/accelerated-integration-staging` (never use `master`)

## Current checkpoint

- **Merged PR:** #353, Rust Tegra GPU virtual-address-space metadata manager.
- **Merged PR:** #355, Rust-owned Tegra GPU backing-memory lifecycle contract.
- **Current staging commit:** `6f5860e12b29a905f31fae7480a9c7893a85e20f`.
- **PR #355 exact head:** `01c9106c54639f42ac0fdf5297684e172d0b7209`.
- **Exact-head CI:** push run [50817616157](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/50817616157) and PR run [50817622678](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/50817622678) both completed successfully. Rust guest runtime validation, host build, Android ARM64 build, Rust NativeActivity packaging, complete debug APK assembly and migration-readiness jobs passed.
- **Post-merge staging CI:** run [50822748438](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/50822748438) was queued at the time of this update. Do not treat exact-head PR CI as post-merge staging validation.

## Scope delivered

The Rust graphics core has a bounded Tegra GPU VA metadata manager and a backing-memory ownership coordinator. The coordinator composes backend-owned allocation objects, VRAM accounting, generation-qualified resource identities, VA mappings, submission pins, dirty CPU-write ranges and fence-gated CPU readback. Eight deterministic host-backend tests cover allocation/release, stale generations, read-only access, partial flushes and out-of-order completion.

## Known blockers and limits

- The memory backend in PR #355 is a deterministic host test backend, not a production Vulkan allocator.
- No real VkDeviceMemory/VkBuffer allocation, device memory-type selection, non-coherent atom-size rounding or physical Adreno 810 cache-coherency validation is implemented.
- The metadata manager is not a complete Tegra PTE/page-table or physical-residency implementation.
- Legacy C++ Vulkan resource and guest-memory paths remain; their call sites are not yet migrated to the Rust owner.
- No physical A059 execution, commercial game compatibility, native-resolution performance or native frame-cadence measurement is claimed.
- No proprietary firmware, keys or ROMs are part of this work.

## Next phase

1. Confirm staging run 50822748438 completes green for commit `6f5860e`.
2. Inspect the existing Rust Vulkan dependencies/device ownership and legacy C++ Vulkan resource call sites before designing the production Rust backend.
3. Implement one focused Rust Vulkan memory backend phase: physical-device memory-type selection, allocation/binding, mapping, correct non-coherent atom alignment and destruction ordering, with deterministic host tests for alignment/overflow and failure rollback.
4. Add ABI/adapter tests before migrating actual resource call sites; do not add new C++ or Kotlin/Java logic.
5. Run exact-head Rust, host, Android ARM64 and full APK checks, then merge only when all required checks pass and verify staging CI.

