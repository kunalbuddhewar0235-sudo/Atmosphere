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

## Explicit limitations

- No descriptor pool/set allocation, descriptor update, command-buffer recording, queue submission, fence tracking, dispatch or readback is included. Pipeline creation is not shader execution.
- The shader subset remains only the existing bounded SM53 FADD/FADD32I vertical slice. Unknown opcodes, unsupported control fields and other stages remain rejected.
- The Phase 3.60 shader-module cache is not yet connected to pipeline creation; this phase creates a temporary module and releases it after pipeline creation.
- No physical Nothing Phone 3a A059 run or commercial-game compatibility result is claimed.
- No new test cases were added in this phase; existing host regressions and the normal exact-head CI pipeline are the build gate.

## Validation

- Exact-head push and PR CI: pending.
- Post-merge staging CI for base commit `ce5903f3`: pending at feature-branch creation.
- Device verification must explicitly confirm that the Adreno 810 accepts the pipeline. APK build success alone does not establish this.

## Next dependency

Phase 3.62 should bind the three Rust-owned GPU buffers to this descriptor layout, record a single-invocation dispatch on a queue that supports compute, retain all buffer/pipeline resources through a real fence, and read back the destination GPR. Only after that diagnostic executes correctly should the path be generalized to more Maxwell instructions or connected to guest NVN draw/dispatch submission.
