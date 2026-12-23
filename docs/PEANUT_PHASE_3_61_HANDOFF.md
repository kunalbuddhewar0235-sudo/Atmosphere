# Peanut Atmosphere — Phase 3.61 handoff

Updated: 2026-12-23

## Base and scope

- Base branch: `android/accelerated-integration-staging`.
- Base commit: `ce5903f3f04f66b56cb579495cf41c1c4281347b` (Phase 3.38 bounded Rust Vulkan memory pool merge).
- Phase 3.60 device-scoped shader-module cache is already present on the base.
- Feature branch: `rust/phase-3.61-sm53-compute-pipeline`.

## Phase 3.61 — bounded SM53 FADD Vulkan compute-pipeline creation

- Added `maxwell_vulkan_compute_pipeline.rs` using the existing `ash` Vulkan dispatch.
- Validates the current FADD SPIR-V contract before driver calls: one `GLCompute` entry point named `main`, local workgroup size 1×1×1, and exactly three set-0 storage-buffer bindings (0, 1 and 2).
- Creates the three-binding descriptor-set layout, pipeline layout and compute pipeline for the already-supported SM53 FADD/FADD32I emitter.
- Partial creation is rolled back in reverse dependency order on every Vulkan error. The temporary shader module is destroyed after successful pipeline creation; the returned non-transferable owner destroys the pipeline, pipeline layout and descriptor-set layout before its borrowed VkDevice can be destroyed.
- Registered the new module in the graphics-core ABI self-check.
- Added an Android NativeActivity startup smoke path that lowers the bounded FADD fixture, emits SPIR-V and asks the selected Vulkan device to create the compute pipeline. The smoke path destroys the pipeline before leaving and logs a precise failure without taking down Activity initialization.

## Device constraints and implementation choices

The target is Nothing Phone 3a (A059): Snapdragon 7s Gen 3 (SM7635), one Cortex-A720 prime core up to 2.5 GHz, three Cortex-A720 performance cores up to 2.4 GHz, four Cortex-A520 efficiency cores up to 1.8 GHz, Adreno 810, Vulkan 1.3-capable driver, 8 GB LPDDR4X-2133 and UFS 2.2 storage.

- Keep this phase on Vulkan 1.1 core functionality and SPIR-V 1.3 even though the device advertises Vulkan 1.3; this avoids depending on optional extensions for a one-instruction bring-up.
- The compute stage uses one workgroup with one invocation. No larger dispatch, parallel CPU worker pool, image allocation, staging copy or persistent 2 MiB constant-buffer allocation is made in Phase 3.61.
- The Activity fixture is a fixed 16-byte stack buffer. This avoids a small transient heap allocation on the UI/runtime startup path.
- Pipeline creation is an initialization-time smoke operation, not per-frame work. The current code does not yet maintain a persistent pipeline cache; add reuse when the pipeline becomes part of the title execution path rather than paying cache-object overhead for a single smoke creation.
- The app's existing memory budget remains authoritative; do not use all 8 GB as an application allocation target. Android, graphics services and the system need headroom, and this phase should not change global RAM budgeting.

## Explicit limitations

- No descriptor pool/set allocation, descriptor update, command-buffer recording, queue submission, fence tracking, dispatch or readback is included. Pipeline creation is not shader execution.
- The shader subset remains only the existing bounded SM53 FADD/FADD32I vertical slice. Unknown opcodes, unsupported control fields and other stages remain rejected.
- The validator checks the storage-buffer shape used by this emitter: StorageBuffer pointers to a Block struct containing one runtime u32 array, 4-byte stride and offset 0, as well as descriptor bindings 0–2.
- The Phase 3.60 shader-module cache is not used for this single one-shot smoke pipeline. Reuse it alongside a persistent pipeline cache when a runtime pipeline cache is introduced.
- No physical Nothing Phone 3a A059 run or commercial-game compatibility result is claimed.
- No new test cases were added in this phase; exact-head CI runs the existing host regressions and Android ARM64/APK builds.

## Validation

- Previous exact-head CI passed for commit `1a9421e`; the corrected commit must pass a fresh exact-head push and PR workflow.
- Device verification must explicitly confirm that the Adreno 810 accepts the pipeline. APK build success alone does not establish this.

## Next dependency

Phase 3.62 should bind the three Rust-owned GPU buffers to this descriptor layout, record a single-invocation dispatch on a queue that supports compute, retain all buffer/pipeline resources through a real fence, and read back the destination GPR. Only after that diagnostic executes correctly should the path be generalized to more Maxwell instructions or connected to guest NVN draw/dispatch submission.
