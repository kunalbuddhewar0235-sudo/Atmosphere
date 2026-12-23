# Peanut Atmosphere — Phase 3.62 handoff

Updated: 2026-12-23

## Base and integration

- Base branch: android/accelerated-integration-staging.
- Base commit: 168430eeccdfd75fe976f82865debdd05833726c (Phase 3.61 merged).
- Parent memory work: PR #389, Phase 3.37–3.38, is already merged in the base ancestry.
- Feature branch: rust/phase-3.62-sm53-fadd-dispatch.

## Phase 3.62 scope

This phase moves the bounded SM53 FADD path from pipeline creation to actual Vulkan execution:

- Allocate guest GPR, predicate and diagnostic CBUF resources through the production Rust TegraGpuMemoryManager and Ash Vulkan memory backend.
- Exercise the Phase 3.38 bounded 4 MiB shared memory-block allocator with a separately budgeted 4 MiB pool reserve.
- Write R1=1.25 and R2=2.75 directly into the persistently mapped GPR backing; initialize the seven predicate words without staging buffers or an intermediate snapshot Vec.
- Bind all three storage buffers at descriptor set 0, bindings 0–2. Descriptor ranges use the logical VkBuffer lengths, not padded VkDeviceMemory reservation sizes.
- Record host-to-compute and compute-to-host VkBufferMemoryBarrier dependencies.
- Submit one 1×1×1 compute workgroup on the existing graphics+compute queue, pin all three resource identities before queue submission, commit only after queue acceptance, and retain them until a real fence or successful device-idle completion.
- Read R3 through the manager's invalidate/readback path, verify 0x40800000 (4.0f), release all resources after the fence, and require the manager's live allocation accounting to return to zero.
- Keep a five-second fence wait limit. On queue-submit or fence-wait errors, attempt device-idle proof before cancelling or releasing anything. If the device cannot be idled, retain the temporary Vulkan wrappers and backing allocations until device teardown instead of risking a free while resources might still be in flight.

## Memory and bandwidth strategy for Nothing Phone 3a A059

Target hardware: Snapdragon 7s Gen 3 / SM7635 with 1× Cortex-A720 Prime up to 2.5 GHz, 3× Cortex-A720 up to 2.4 GHz, 4× Cortex-A520 up to 1.8 GHz, Adreno 810, Vulkan 1.3-capable driver and 8 GB LPDDR4X-2133.

- Use the existing HOST_VISIBLE memory backend, which prefers HOST_COHERENT and DEVICE_LOCAL properties when the device exposes them. This keeps this small GPU/CPU-shared state path directly mapped and avoids a redundant staging copy.
- Reuse Phase 3.38 pool blocks for the three small diagnostic buffers; suballocation starts and reservations remain aligned to Vulkan requirements and non-coherent atom size.
- Use 1 KiB for GPRs, 28 bytes for predicates, and one 4 KiB CBUF placeholder because this register-form fixture does not issue a constant-buffer load. A CBUF-form instruction must allocate and bind the full 2 MiB addressable region before execution is enabled.
- Do not allocate all 8 GB, pin CPU cores, force maximum GPU clocks, change native resolution/FPS, or bypass Android's thermal/memory governor. Those actions would increase LMKD and sustained-throttling risk rather than improve useful bandwidth.
- One invocation proves end-to-end GPU execution; it cannot saturate the CPU/GPU or memory bus. Real bandwidth scaling requires batching many guest instructions/workgroups and minimizing per-dispatch fences, not increasing this diagnostic's allocation size.

## Boundaries

- The shader remains only the existing bounded SM53 FADD/FADD32I subset, not general Maxwell/NVN or commercial-game shader execution.
- This startup dispatch is a correctness bring-up path and still synchronously waits for a fence; production gameplay should batch work and use asynchronous fence retirement.
- No new unit-test cases are added. Existing host regressions, Android ARM64 builds and APK packaging validate integration. A physical A059 run is still required to confirm actual Adreno 810 driver behavior and sustained performance.

## Validation

- Exact-head push and pull-request workflows: pending.
- Post-merge staging workflows: pending.
- Device run, thermal validation, and actual bandwidth measurements: not yet performed.

## Next

After a successful A059 dispatch/readback, replace this one-shot startup path with a persistent batched Maxwell compute executor that shares submission serials, descriptor allocations, pipeline cache entries, and resource leases with the real title rendering path.
