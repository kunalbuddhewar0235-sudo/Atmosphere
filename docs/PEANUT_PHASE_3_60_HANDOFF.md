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


## Merge checkpoint — 2026-12-23 04:59 IST

- PR #388 merged by squash into android/accelerated-integration-staging at `6b3ceeac6876797fd4fb0df9d861dbbdc74c8d03`.
- Exact-head push workflow #4416 (run 51187130206) and PR workflow #4417 (run 51187142598) both completed successfully. All three jobs passed: deterministic Rust host regressions/host static library/Android ARM64 core and NativeActivity builds; complete ARM64 debug APK assembly and JNI/manifest verification; migration-readiness report.
- Source review confirmed the cache stores full SPIR-V words alongside the versioned digest, verifies full-word equality on hits, and owns modules through non-transferable RAII wrappers. It is device-scoped and explicitly requires clear/drop before device destruction.
- Merge succeeded. Post-merge staging push workflow #4418 (run 51198191412) is queued; staging validation is not yet complete.
- No physical Nothing Phone 3a test, guest dispatch, pipeline creation, or game compatibility/performance result is claimed.
- Next: verify #4418 on the merge commit. Only then start Phase 3.61, a narrowly scoped compute pipeline-layout/pipeline creation path for the existing supported FADD SPIR-V diagnostic slice.
