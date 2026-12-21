# Peanut Atmosphere development handoff

**Updated:** 2026-12-21
**Target:** Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, ARM64
**Integration branch:** `android/accelerated-integration-staging` (never use `master`)

## Current checkpoint

- **Merged PR:** #353, Rust Tegra GPU virtual-address-space metadata manager.
- **Staging commit:** `053c4c59e19882bf1682068d5c7860986e01de8e`.
- **Feature head:** `e915de024f2f7205be45349d74cce9785e6ec76a`.
- **PR:** https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/353
- **Exact-head CI:** push run #3723 (50809539712) and PR run #3724 (50809607227) both completed successfully. Both ran Rust core tests, host static-library build, shader compatibility tests, Android ARM64 cross-build, Rust NativeActivity verification, complete debug APK assembly, APK manifest/library verification and artifact upload.
- **Post-merge staging CI:** not yet visible in the Actions run listing for the new merge commit at the time of this update. Do not treat the previous staging run on `8cd3846` as validation of this merge.

## Scope delivered

The Rust graphics core now contains a bounded metadata-level Tegra GPU VA manager: explicit VA regions, checked geometry, generation-qualified memory registrations, first-fit reservations, fixed-offset mappings, exact unmap/free, generation-preserving range resolution, bounded state and concurrent access regressions.

## Known blockers and limits

- This is not a Tegra page-table/PTE implementation and does not implement physical residency, compression, cache policy or CPU/GPU coherency.
- The old C++ manager and its call sites have not yet been removed or migrated.
- No physical A059 execution or sustained performance validation is claimed.
- The complete Rust migration, NVN renderer and Switch-game compatibility remain unfinished.
- No proprietary firmware, keys or ROMs are part of this work.

## Next phase

1. Confirm the post-merge staging workflow for `053c4c59` completes green.
2. Start a focused Rust GPU allocation/backing-memory ownership and mapping integration phase against `GpuAllocationIdentity`, with deterministic stale-generation, bounds and lifetime regressions.
3. In a separate ownership lane, expand Maxwell SM53 decoding only where instruction encodings and semantics are supported by repository evidence or verified research; fail closed otherwise.
4. Build the Rust Vulkan resource/descriptor/pipeline path against the shared contracts; do not claim shader-module creation is dispatch.
5. Keep integration PRs small and run exact-head host Rust, native/Android ARM64 and APK checks before merge; re-run staging CI after every merge.
