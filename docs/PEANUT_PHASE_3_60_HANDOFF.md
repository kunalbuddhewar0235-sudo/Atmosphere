# Peanut Atmosphere — Phase 3.60 handoff

Updated: 2026-12-23

## Base and validation

- Base: android/accelerated-integration-staging at 3c9e69d8eaabcba008c08d8ba9116d51f78c82d5.
- Previous PR #387 (Phase 3.59) is merged.
- Post-merge push workflow #4412 completed successfully: Rust guest runtime validation, ARM64 debug APK packaging/NativeActivity verification, and migration readiness all passed.
- No device gameplay or performance measurement is claimed.

## Phase 3.60 — device-scoped shader module cache

- Adds DeviceShaderModuleCache in Rust.
- Cache is tied to one Vulkan device and matching create/destroy dispatch pointers.
- Cache key is versioned and hashes SPIR-V words using the crate's SHA-256 implementation.
- A cache hit additionally compares the full word sequence; a digest collision cannot return a different module.
- Cache owns non-transferable OwnedVulkanShaderModule values; clear/drop destroys entries while the device must still be alive.
- Adds deterministic fake-driver regressions for reuse, exactly-once cleanup, null-device rejection, and digest sensitivity.
- This is an in-memory module cache only. It does not add pipeline caching, descriptors, command recording, queue submission, dispatch, persistence or game compatibility.

## Required checks

Run exact-head Rust host regressions, host static library, Android ARM64 cross-build, NativeActivity/debug APK packaging, ABI/export and migration-readiness workflows. Inspect failures and fix them on this feature branch. Do not merge until all required exact-head checks pass; then verify post-merge staging CI.

## Next phase

Only after this phase is validated and merged, add the narrow compute pipeline-layout/pipeline creation path for the already-supported FADD SPIR-V slice. Keep device ownership and destruction ordering explicit; do not claim Maxwell-wide shader support.
