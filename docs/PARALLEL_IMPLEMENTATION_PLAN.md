# Parallel implementation plan — Rust-first integrated runtime

**Checkpoint base:** 4c7cfd51d20f36c7e9e7f5c498e131b16458db22 (Phase 3.58 merged)
**Target:** Nothing Phone 3a A059, Snapdragon 7s Gen 3 / Adreno 810, Android 17, ARM64
**Policy:** work only on android/accelerated-integration-staging and feature branches based on it. Never use master.

## Goal

Develop the remaining emulator as coordinated workstreams that share explicit Rust contracts and integrate continuously. Do not wait for every module to finish before connecting them, and do not create isolated implementations with incompatible memory, descriptor, resource or scheduling models.

"Parallel" means independent module ownership and concurrently reviewable feature branches. It does not mean bypassing dependencies, merging unvalidated branches, or pretending that independent CI proves cross-module correctness.

## Current baseline

- Phase 3.58 is merged: commit 4c7cfd51d20f36c7e9e7f5c498e131b16458db22.
- The bounded shader path currently covers a Switch SM53 FADD/FADD32I diagnostic compute slice, typed IR, SPIR-V 1.3 output and a narrow Vulkan shader-module adapter.
- It does not yet create Vulkan descriptor layouts, pipelines, command buffers, dispatches, graphics pipelines or swapchain presentation.
- The Rust crate already contains guest memory, AArch64 CPU pieces, process/scheduler/service foundations, package/NCA/NSO parsers, GPU command/state validation, resource lifetime tracking and submission tracking. Existing code is not equivalent to full CPU, Horizon, NVN or game compatibility.
- The Android repository still contains legacy C++ and Kotlin/Java source. The project-wide 100% Rust requirement remains unfinished.
- CI and host tests do not establish physical Adreno 810 execution, game compatibility, native-resolution performance or sustained thermal behavior.


## GPU backing-memory ownership checkpoint

The Rust GPU-memory owner is implemented in `tegra_gpu_memory.rs` and composes the existing Tegra GPU-VA manager, VRAM budget tracker, generation-safe resource registry and submission tracker.

- Allocations own a backend-provided backing object, a non-reused memory handle, a generation-qualified resource ID, a bounded GPU-VA reservation/mapping and VRAM accounting.
- Release is rejected while any prepared or submitted workload references the resource. Mapping and in-flight pins are released only through the matching unmap and contiguous submission-completion lifecycle.
- Guest VA resolution checks the mapping's captured allocation generation and the declared resource access right.
- CPU writes are tracked as dirty byte ranges and flushed before queue submission. Partial explicit flushes preserve unflushed intervals.
- CPU reads invalidate their range and are rejected until the contiguous completion watermark covers the resource's latest GPU-write serial. Out-of-order fence completions retain pins conservatively.
- Eight deterministic tests cover allocation/release, mapping resolution, stale generations, submission pinning, out-of-order completion, dirty-range flushing and GPU-write readback ordering.

**Concrete Rust backend slice:** `ash_vulkan_memory.rs` now implements the `GpuMemoryBackend` contract with Ash 0.38. It creates one `VkBuffer` and `VkDeviceMemory` object per allocation, queries buffer memory requirements, selects a compatible HOST_VISIBLE memory type (preferring HOST_COHERENT and DEVICE_LOCAL), binds and persistently maps the allocation, performs bounded CPU copies, skips cache operations for coherent memory, and rounds non-coherent flush/invalidate ranges to `nonCoherentAtomSize` (using `VK_WHOLE_SIZE` at the allocation end). Vulkan object destruction is owned by the backing object and follows unmap -> destroy buffer -> free memory order. Manager teardown releases idle allocations but intentionally retains any backing still referenced by prepared or submitted work when no live fence collector remains; orderly shutdown should retire all submissions first. Pure host tests cover memory-type selection, cache-range alignment and teardown lifetime behavior.

**Still not integrated:** the Android NativeActivity does not yet create/pass a Vulkan device to this backend; `TegraGpuMemoryManager` is not yet instantiated with it in the running renderer; descriptor/pipeline/command submission callsites still need to consume the backing VkBuffer; image allocations, suballocation arenas, device-local upload/readback staging and queue ownership remain future slices. No physical Adreno 810 allocation/coherency test has been run. This checkpoint is a real Ash backend implementation, not evidence of live device execution or completed removal of the legacy C++ Vulkan owner.

## Six coordinated workstreams

| Lane | Ownership boundary | Parallel deliverable | Required integration evidence |
|---|---|---|---|
| A. Maxwell frontend | maxwell_shader_program.rs, maxwell_shader_instruction.rs, maxwell_shader_opcode.rs, maxwell_shader_operand.rs, new opcode-family modules | Evidence-backed SM53 decoder, instruction semantics, CFG and per-op golden vectors | Unsupported opcode/control/side-effect rejects with original guest PC and word |
| B. Shader IR/compiler | maxwell_shader_ir.rs, maxwell_shader_spirv.rs, new IR-pass/backend modules | Typed guest IR, numeric semantics, validation, SPIR-V stages and reflection | Differential CPU vectors, IR validator, spirv-val, stage/descriptor reflection |
| C. Vulkan execution | maxwell_vulkan_shader.rs and new maxwell_vulkan_runtime.rs | Rust-owned device/queue/resource/pipeline/descriptor/command/sync/presentation path | Vulkan loader tests, ownership/lifetime tests, validation layers and Android ARM64 build |
| D. GPU memory/NVN | new GPU-VA/allocation modules plus maxwell_pushbuffer.rs, maxwell_render_state.rs, resource_registry.rs | Guest GPU mappings, allocation identity, cache-coherent uploads, NVN resource/state translation | Bounds/overflow/generation tests, CPU/GPU synchronization tests, descriptor mapping tests |
| E. CPU/Horizon | a64_cpu.rs, a64_fp.rs, guest_memory.rs, guest_scheduler.rs, guest_process*.rs, guest_sync*.rs, horizon_svc.rs | Instruction coverage, process/thread lifecycle, services, IPC, waits/events and memory semantics | Reference vectors, scheduler/service integration, lifecycle/rollback stress tests |
| F. Content/platform runtime | package/, nca_*.rs, npdm*.rs, nso*.rs, title loaders, peanuts-android-shell, then removal of legacy app adapters | Validated title content -> executable -> guest process -> session/presentation; migrate Android shell and remove C++/Kotlin/Java runtime paths | Malformed package corpus, lawful homebrew boot tests, ARM64 packaging and no legacy implementation dependency |

Each lane may have multiple feature branches, but one lane owns its listed files at a time. Shared files such as lib.rs, Cargo.toml, the IR contract and CI workflow are integration-owner-only. Feature branches must be rebased or recreated from the latest staging checkpoint before merge.

## Shared interface rules

parallel_runtime_contracts.rs provides the first common versioned handoff types:

- ShaderArtifactContract: validated SPIR-V, stage, IR/backend revisions, source digest, required feature mask, entry point and descriptor layout.
- ShaderCacheKey: guest source identity plus IR/backend/SPIR-V revisions and the actual Vulkan device/driver fingerprint. Driver-specific pipeline caches must not be reused across different device/driver identities.
- GpuAllocationIdentity: generation-safe Rust resource ID, GPU virtual address, range and access rights.
- ResolvedShaderBinding: explicit descriptor-to-allocation mapping with permission and bounds checks.
- PreparedGpuSubmission: nonzero submission serial, work kind, command count and unique resource IDs to pin through completion.

These are validated Rust data contracts. They do not create Vulkan objects or imply that each lane is already wired into the running application. A consumer must reject unsupported feature bits rather than interpreting unknown bits optimistically. Descriptor reflection is authoritative; callers must not infer a resource layout from shader names.

## Dependency graph

- A and B can expand in parallel once decoder-to-IR semantics and numeric expectations are reviewed. Both use the same typed IR; semantic changes require golden tests.
- C and D can develop in parallel against GpuAllocationIdentity, descriptor contracts and PreparedGpuSubmission. C owns Vulkan objects; D owns guest GPU addresses and allocations.
- E is largely independent of shader instruction decoding, but title execution and graphics service integration depend on stable process, memory and service contracts.
- F can improve package verification and executable parsing in parallel. The final title-launch path depends on E's process-start API and D/C's GPU session lifecycle.
- End-to-end acceptance must combine A+B+C+D with E+F; no isolated lane can claim game compatibility.

## Integration gates for every feature branch

1. Branch from the latest verified staging commit; never target master.
2. One coherent vertical slice per PR, with a declared owner and explicit files.
3. Exact-head host Rust tests, formatting/lint if configured, SPIR-V validation where applicable, host static-library build, Android ARM64 cross-build and NativeActivity/APK packaging checks.
4. Test the combined staging head after each merge. A green feature-branch CI is not a substitute for post-merge integration.
5. Unsupported operations, missing capabilities, stale allocation generations, invalid ranges and guest faults must fail closed.
6. Keep proprietary firmware, title keys and game content out of the repository and CI fixtures.

## Device constraints and acceptance

- Target ARM64 / Android 17 / Adreno 810; query Vulkan capabilities from the device rather than assuming optional support from the GPU name.
- Preserve game-native resolution and guest frame cadence. Do not unlock 90/120 FPS, generate frames or silently lower render resolution.
- Enforce the conservative guest memory budget and retain host/Android memory headroom.
- Measure queue waits, GPU/CPU time, cache hit rates, frame-time percentiles, memory and sustained thermal behavior before making performance claims.
- First device validation uses lawful homebrew and deterministic test shaders; only then proceed to user-owned game testing.

## Immediate execution order

1. Shared runtime contracts are merged and registered in the Rust core.
2. Lane D has merged the Rust Tegra GPU-VA metadata manager and the Rust backing-memory owner. The owner composes allocations, generation-safe mappings, submission pins and cache-maintenance operations. The next feature branch now provides an Ash-backed VkBuffer/VkDeviceMemory implementation with persistent mapping and non-coherent atom alignment; renderer/device creation wiring, live submission use and physical Adreno validation remain next.
3. Start lanes A/B with the next arithmetic subset and common IR, while lane C builds the Vulkan device/descriptor/pipeline path and implements the GPU-memory backend against the shared contracts.
4. Continue E's Horizon/process/synchronization work and F's content-to-process startup work concurrently, keeping integration ownership separate.
5. Integrate through the real Rust NativeActivity path; retire the legacy C++/Kotlin/Java implementation rather than adding new bridges.
6. Test on the physical A059 only after exact-head and post-merge CI are green.

The project is not complete at this checkpoint. This plan is the integration contract and ownership map for finishing it without postponing integration until the end.
