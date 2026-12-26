# Peanuts Native graphics and shader pipeline audit — 2026-12-26

## Scope and evidence

Compared the original `igawa6/peanuts-native` Android Vulkan documentation with the current Peanuts Atmosphere Rust renderer. The upstream project documents its Android path in `peanuts-docs/development/android/SHADERS.md` and `peanuts-docs/development/development.md`.

The Peanuts Native Android pipeline is materially different from this project's renderer:

- It extracts game shaders offline, translates them to Vulkan SPIR-V, validates every module with `spirv-val --target-env vulkan1.3`, and packages a versioned shader library.
- Its library version is derived from the translator/ABI chain. Per-shader build results are resumable; delta updates retain unchanged entries and rebuild only changed shaders.
- The Android replay has a dedicated Vulkan descriptor ABI and a separate replay implementation for variants, alpha test, pipelines, draws and dispatches.
- The documented DKB data set contains 22,852 translated shaders and 24,034 modules. The documentation explicitly says those modules had not yet all passed through Adreno's compiler and that no DKB title frame had been drawn on-device at the time of the report.
- The first documented Android target is Adreno 840, not Adreno 810. These results are not an A059 benchmark.

## Current Peanuts Atmosphere path

This project already has a Switch-oriented `NvDrv → Maxwell → Vulkan` path:

- Rust Maxwell command/state/shader frontend and SPIR-V emission.
- Device-scoped Vulkan shader-module cache in `maxwell_vulkan_shader_cache.rs`.
- Vulkan graphics/compute pipeline creation and persisted device pipeline-cache data in the Android shell.
- Authenticated guest buffer uploads, content-revision invalidation, GPU pins and fence-gated retirement.
- System Vulkan by default with optional custom Vulkan loader support; custom Turnip is not assumed to be faster or more correct on Adreno 810.

The current renderer is a native guest-command translation path, not a drop-in consumer of Peanuts Native's offline shader-library format. Its translation coverage and device shader compilation success have not yet been measured against the same retail shader corpus.

## Verdict

**Peanuts Native is superior in shader-library production and cache lifecycle engineering; the current Peanuts Atmosphere renderer remains the correct owner of Switch guest command semantics and resource lifetime.** Do not replace NvDrv/Maxwell or import the whole replay backend.

Adopt these techniques in separate, testable increments:

1. A versioned shader-cache key that includes translator revision, SPIR-V target environment, descriptor ABI, device vendor/device ID and relevant driver UUID.
2. Per-shader resumable compile records with bounded parallelism and deterministic output.
3. SPIR-V validation before cache publication; reject invalid or partially written modules.
4. Delta rebuilds keyed by shader content hash and translator-chain version.
5. Keep shader preparation off the render thread and publish modules/pipelines only after successful compilation.
6. Keep device pipeline caches separate by Vulkan physical-device/driver identity and enforce a strict disk/RAM budget.

Do **not** copy the Peanuts Native descriptor ABI, game-specific translator answers, Adreno 840 assumptions, or its renderer wholesale. Porting the upstream translator itself requires a compatibility and license review plus identical shader-corpus tests; no performance claim is justified without A059/Adreno 810 measurements.

## Stage 1 acceptance tests for any adopted shader work

- Same guest shader corpus and same expected SPIR-V semantics for both implementations.
- `spirv-val` passes for every emitted module.
- Deterministic cache rebuild and successful interrupted-build resume.
- Delta cache output equals a clean full rebuild byte-for-byte.
- Pipeline/module cache invalidation on driver UUID or ABI change.
- A059 Adreno 810 compile and guest draw-to-display evidence; emulator-only validation is insufficient.
