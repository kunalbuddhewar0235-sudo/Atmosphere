# Peanut Atmosphere development handoff

**Updated:** 2026-12-22  
**Target device:** Nothing Phone 3a (A059), Snapdragon 7s Gen 3 / Adreno 810, Android 17/API 37, ARM64  
**Integration branch:** `android/accelerated-integration-staging` (never use `master`)

## Verified checkpoint

- **Staging HEAD:** `8043d21f6d3f2bb706e3a719bf7a1cab97aadbed` — Phase 3.30 merge.
- **Merged PR #365 / Phase 3.20:** bounded Rust AArch64 static-ELF execution path; merge commit `c3c7c94fcb8cb4860779dec0e36db717eed5f9cb`.
- **Merged PR #366 / Phase 3.21:** persistent Rust guest-process and memory lifecycle; merge commit `873e4619cf0d0dc434412ab3fb6106083af69f0f`.
- **Merged PR #367 / Phase 3.22:** authenticated Rust title execution orchestration; merge commit `f838ec12f6e5e57f4f01add94e92dd6df35f75d0`.
- **Merged PR #368 / Phase 3.23:** Rust-owned Android NSP/XCI descriptor ingress; merge commit `614b76528e8c412175576821a7f0ee1e63e869c1`.
- **Merged PR #377 / Phase 3.28:** Rust-backed production guest-buffer cache and fence lifecycle; merge commit `d4fc9feca8567e1f94aa4d6e039f22ac2fbd407d`.
- **Merged PR #378 / Phase 3.29:** direct authenticated title GuestMemory upload into Rust Vulkan backing; merge commit `6373e3c6f9e9663d6cde67492a0b6156b8dbed3d`.
- **Merged PR #379 / Phase 3.30:** per-process software Tegra GPU-VA mapping into process-owned GuestMemory; merge commit `8043d21f6d3f2bb706e3a719bf7a1cab97aadbed`.

## CI evidence

- **Phase 3.28 staging workflow #4100:** completed successfully on staging commit `d4fc9feca8567e1f94aa4d6e039f22ac2fbd407d`. [Workflow #4100](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/51027357933)
- **Phase 3.29 staging workflow #4116:** completed successfully on staging commit `6373e3c6f9e9663d6cde67492a0b6156b8dbed3d`, including Rust/native validation and full ARM64 debug APK packaging. [Workflow #4116](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/51035546418)
- **Phase 3.30 exact-head push workflow #4141:** completed successfully on feature head `8009cbb416fb1c1c2f251af2bdca9320d1e69205`. Rust unit/integration tests, host static library, shader compatibility, Android ARM64 Rust core, NativeActivity verification and full ARM64 debug APK/JNI/manifest packaging all passed. [Workflow #4141](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/51038955330)
- The separate Phase 3.30 PR-triggered run #4142 was still active when the PR was merged; it is **not** recorded as a passed run. The identical exact-head push run #4141 is the completed validation evidence.
- **Post-merge staging workflow #4143** was triggered for commit `8043d21f6d3f2bb706e3a719bf7a1cab97aadbed` and was still running when this handoff was prepared. Verify its terminal result before advancing to the next runtime phase. [Workflow #4143](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/51043506177)

## Delivered integration and exact boundaries

- **Phase 3.20:** a bounded Rust AArch64 static-ELF interpreter/diagnostic path exists. This is not broad instruction-set coverage or commercial-title compatibility.
- **Phase 3.21:** Rust owns persistent guest-process memory and selected process/thread lifecycle behavior and SVC handling.
- **Phase 3.22:** the Rust authenticated title runtime consumes typed verified CNMT/package data, authenticates supported NCA/NPDM content, loads supported NSO/MOD0 content and creates a process-owned main thread. The production PFS0 Rust API includes metadata-NCA discovery; this is not yet an end-to-end Android UI launch path for NSP and XCI.
- **Phase 3.23:** Rust provides bounded random-access NSP/PFS0 and XCI/HFS0 package ingress/inspection from a duplicated Android SAF descriptor. UI selection and platform descriptor handling still cross Android/native boundaries.
- **Phase 3.28:** Rust Ash owns live guest-buffer VkBuffer/VkDeviceMemory backing, persistent mapping, cache flush/invalidate and generation/fence resource pins. The existing C++ renderer remains the authority for VkDevice, queues, queue submissions and fences; C++ cache identity/revision metadata and shared_ptr leases remain.
- **Phase 3.29:** authenticated title-session CPU GuestMemory ranges can be copied directly into Rust-owned persistently mapped Vulkan backing, with region revisions, permission checks, a bounded 64 MiB request size and flush-before-publish ordering.
- **Phase 3.30:** each guest process now owns a generation-qualified software Tegra GPU-VA map. It resolves a fully mapped GPU-VA range to that process's GuestMemory and exposes title-session/C ABIs plus a Rust Vulkan upload entry point. Reads fail closed for stale identities, unmapped ranges and unreadable guest memory.

## Known blockers and limits

- Phase 3.30 does **not** construct hardware Tegra PTEs, emulate nvhost-AS, or implement NVMap/MapBufferEx service semantics, physical page residency, compression/cache attributes or hardware page-table invalidation.
- The live Maxwell GuestBufferCache/draw caller has not yet been migrated to consume the Phase 3.30 title-session GPU-VA upload entry point. The new API is an integration boundary, not proof of connected game rendering.
- Phase 3.28 covers guest buffer backing, not textures/images, render targets, samplers, descriptor bundles or the complete GPU resource model.
- Maxwell command execution, NVN state translation, broad shader translation and full guest GPU submission remain incomplete.
- The Rust title runtime is not yet a complete homebrew-to-rendered-frame pipeline. Full Horizon HLE/SVC/IPC coverage, broader AArch64 execution, audio and controller integration remain outstanding.
- The Android app still has platform UI/SAF/JNI boundaries; a packaged Rust NativeActivity build does not establish that the entire installed app UI/runtime is already 100% Rust.
- Physical Nothing Phone 3a execution and sustained GPU/memory/thermal validation remain outstanding. CI compilation does not prove the runtime works on the device.
- Do not claim Switch-game compatibility or native-resolution/native-frame-cadence performance without measured A059 results. Preserve native game resolution and native frame cadence; do not add resolution downscaling, frame generation or FPS unlocking.
- Keep the app's conservative usable-memory ceiling at approximately 4 GiB. The authenticated title runtime's current default logical guest-memory budget is 1 GiB; do not silently raise it.
- Use only lawful homebrew/test fixtures and user-provided content/keys. Do not add proprietary firmware, keys or copyrighted ROMs to the repository or modify user-owned content.

## Next development phase

**Phase 3.31 — connect live Maxwell vertex/index resources to the Rust title GPU-VA upload path.**

1. Trace the live Maxwell vertex/index-buffer resolution and GuestBufferCache call sites from command ingestion to draw submission.
2. Add a narrow adapter that passes the authenticated title-session handle, validated guest GPU VA, exact byte range, access policy and content revision to the Rust upload API.
3. Make the Rust-owned Vulkan allocation token the cache backing identity; preserve generation checks and C++ renderer fence authority until the queue/fence adapter is also migrated.
4. Ensure cache refresh follows guest-memory revisions and never reuses stale GPU-VA or memory-object generations.
5. Add deterministic host regressions for vertex/index reads, partial/out-of-bounds ranges, stale mappings, invalid sessions, revision changes, failed upload rollback and fence-delayed release.
6. Run exact-head Rust, host, Android ARM64, NativeActivity and full debug APK CI; merge only after required checks pass, then verify post-merge staging CI.
7. Do not claim live rendering until a controlled homebrew draw fixture is actually submitted through the connected path and later validated on the A059.

This file records verified repository state and explicit gaps; it is not evidence of physical-device execution or game compatibility.
