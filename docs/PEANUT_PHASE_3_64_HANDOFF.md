# Peanut Atmosphere — Phase 3.64 handoff

Updated: 2026-12-23

## Base and integration

- Base: android/accelerated-integration-staging.
- Base commit: 898cc5431eb77aacd86caf70a5df24fc67a4bc7c (Phase 3.63 merge).
- Feature branch: rust/phase-3.64-persistent-sm53-executor.
- Phase 3.37 process coordination (PR #328), Phase 3.38 process-owned thread resources (PR #329), the Phase 3.37–3.38 pooled Vulkan memory path (PR #389), Phase 3.61 pipeline creation, Phase 3.62 dispatch/readback and Phase 3.63 SoA batched shader execution are in the base ancestry.
- This executor directly consumes PR #389's Ash-backed Tegra memory-manager/pool path. The CPU process/thread coordinator from PRs #328/#329 is present on staging but is not yet connected to this synthetic FADD diagnostic's guest register inputs.

## Phase 3.64 scope

Replace per-dispatch Vulkan object churn with a bounded persistent two-slot executor:

- One validated SM53 compute pipeline and one descriptor pool for two descriptor sets.
- Two persistent command buffers and two reusable fences; each command buffer is recorded once.
- Two GPR and predicate backing pairs from the Rust-owned Tegra memory manager; one immutable shared CBUF backing.
- Repeated batches use monotonically increasing serials and PreparedGpuSubmission leases.
- Fence polling retires individual serials. The Rust contiguous completion watermark is the only condition that makes a slot reusable; it is re-read per slot so out-of-order fence signals cannot trigger double retirement.
- A signaled fence is host-waited with zero timeout before mapped readback. If fence reset or queue submission fails, the prepared lease is canceled only after the appropriate recovery; a rejected submission gets a fresh signaled fence after successful device-idle proof. If idle cannot be proven, resources are retained.
- No vkDeviceWaitIdle in the normal submit/retire path. Back-pressure applies only when both slots are in flight.
- After batches complete, validate readback from both slots. Resource ownership remains persistent until executor drop.
- Teardown waits for device idle once, completes manager leases, destroys fences/pools, then lets pipeline and memory-manager owners release resources. If idle cannot be proven, retain manager/pipeline wrappers and leave final reclamation to VkDevice teardown.

## Nothing Phone 3a A059 resource budget

- Two slots: 2 × 4 MiB GPR planes, 2 × 112 KiB predicate planes, one 4 KiB CBUF placeholder.
- 16 MiB GPU VA region, 256 MiB manager budget, with Phase 3.38 pool reserve bounded by the backend policy.
- Each slot uses 64 invocation workgroups over 4,096 independent guest states.
- Inputs are initialized once per slot using at most four scoped CPU workers. Each repeated submit reuses mapped backing and does not allocate new descriptors, command buffers, fences or pipelines.
- This is bounded multi-submit overlap, not a claim of peak device bandwidth. Android LMKD and thermal controls remain intact.

## Boundaries and validation

- Shader support remains the bounded SM53 FADD/FADD32I subset; no general Maxwell/NVN/game rendering support is claimed.
- Activity bring-up submits eight batches through the two-slot executor; this is not a sustained game workload.
- Exact-head host regressions, Android ARM64 NativeActivity build and APK package checks are pending.
- No physical A059 execution, GPU-bandwidth measurement, thermal soak or frame-time benchmark has been performed.

## Next

Integrate the executor into the guest shader scheduler/render loop; feed it real guest draw/dispatch workloads and share its asynchronous fence retirement with persistent title resources and device-fingerprinted pipeline caching.
