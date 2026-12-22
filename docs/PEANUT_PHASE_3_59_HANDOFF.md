# Peanut Atmosphere — Phase 3.59 handoff

Updated: 2026-12-23

## Current phase

Phase 3.59 — owned Vulkan shader-module lifetime.

## Base and scope

- Feature branch: `rust/phase-3.59-owned-vulkan-shader-module`.
- Branch was created directly from `android/accelerated-integration-staging`; no master history is used.
- Previous confirmed milestone: PR #351 (Phase 3.58) merged at `4c7cfd51d20f36c7e9e7f5c498e131b16458db22`.
- Phase 3.58 exact-head PR workflow #50804713899 passed; post-merge staging workflow #50806022496 passed all three jobs. A subsequent redundant run #50806399601 was cancelled after the successful run and is not a failure.
- PR #351 established a bounded Switch SM53 FADD/FADD32I compute-shader vertical slice and SPIR-V validation. It explicitly does not provide general SM53 ISA coverage, pipeline creation/dispatch, graphics stages, swapchain presentation or on-device execution.

## Phase 3.59 change

- Adds `OwnedVulkanShaderModule` in `rust/peanuts-graphics-core/src/maxwell_vulkan_shader.rs`.
- The non-Clone owner retains the originating device, shader handle and matching destroy function; Drop destroys the handle once.
- The type is deliberately not Send/Sync and documents that the Vulkan device and dispatch function must outlive the owner and that destruction must occur on an allowed thread.
- Adds a deterministic fake-driver regression proving no early destruction and exactly one destruction at Drop.
- Existing raw-handle create/destroy functions remain available for explicit caller-managed ownership.
- No pipeline, descriptor, command-buffer, queue, dispatch or swapchain behavior is added.

## Validation state

- The source change is committed on the feature branch; exact-head CI has not yet run.
- Required next evidence: Rust host tests, host static library, Android ARM64 cross-build, NativeActivity/debug APK packaging, ABI/export checks and migration readiness.
- Do not merge until all required exact-head checks pass. After merge, verify the staging workflow on the merge commit.
- No physical Nothing Phone 3a A059 execution or performance measurement is claimed.

## Next phase

After Phase 3.59 passes CI and merges, integrate shader-module ownership with a device-scoped shader cache/resource registry. Cache keys must include the validated SPIR-V contents and relevant shader/resource ABI; cache teardown must occur before device destruction. Keep the current single FADD compute slice bounded and fail closed for unsupported shader operations.
