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


## Scheduled-run addendum — 2026-12-22 20:59 IST

- **Phase 3.34 / PR #384:** squash-merged to `android/accelerated-integration-staging` at `2397b236749db30f255aa848b37c6b1d871366ab`. Exact-head push workflow #4285 (run `51084551761`) passed all three jobs: Rust guest runtime production validation, ARM64 debug APK assembly/JNI/NativeActivity packaging, and migration readiness report. The PR-triggered run #4282 was cancelled; it is not counted as a failure or as the passing evidence.
- **PR #385 / Android controller and touch ingress:** six input commits originally sat on top of PR #384's pre-squash head. After PR #384 was squash-merged, retargeting PR #385 directly to staging made its diff include the 54 already-merged PR #384 commits. PR #385 was therefore converted to draft and its description updated to forbid merging in this stacked form. Recreate/rebase only the six input commits on current staging, then run exact-head CI. Previous input-head run #4298 passed all three jobs, but does not validate a clean rebased diff.
- **Current blocker:** clean PR #385 input-only rebase; no new staging post-merge workflow run was returned by the commit-run lookup at this checkpoint. Verify staging CI before merging further runtime work.
- **Input implementation boundary:** Android key/gamepad/joystick/touch ingress now reaches bounded per-title Rust state, but there is no guest-visible Horizon `hid`/`hid:sys` service, 0x40000 HID shared-memory/ring-LIFO, HIPC/TIPC command path, HID event handle, or guest polling yet. No in-game controller/touch claim.
- **Next phase:** first reconstruct PR #385 as a focused input-only PR against staging; then implement process-owned Horizon HID shared memory and guest service dispatch. Keep the nvdrv backend bounded until complete HIPC/TIPC service transport and independent GPU address-space ownership are implemented.
- **Validation policy:** no new tests are added per current project direction; production build/package CI is not a substitute for deterministic regressions or physical A059 gameplay validation. Do not claim Switch compatibility or native-resolution/native-cadence performance without device measurements.


## Scheduled automation checkpoint — 2026-12-23 15:00 IST

- **Staging HEAD:** `136ada3cd969c2bfed4dbf7ff2801d770c137129` (Phase 3.65.1 UFS positional-read optimization); this is newer than the previous handoff's `58e2370b`.
- **Phase 3.65:** staging ancestry includes `52762de83caad15017571e2668b4a3555f89bb3b`; Phase 3.65.1 is `136ada3cd969c2bfed4dbf7ff2801d770c137129`.
- **Open PR #397:** Phase 3.66 Maxwell command-state integration, branch `rust/phase-3.66-maxwell-command-state-integration`, initial reviewed head `9fe4c33a13e47db01ac9d673417ba94b371c1f61`. It adds process-owned transactional FIFO_DMA decode into B197/render-state snapshots and preserves ordered method writes for downstream decoding. It does not decode shader launches or route NVDRV/NativeActivity submissions.
- **CI before this addendum:** exact-head run `51296085275` passed Rust host/production/ARM64/NativeActivity validation, APK assembly, JNI/manifest verification and artifact upload. A newer PR workflow `51297459138` had Rust/native validation passed while APK assembly was still in progress at inspection.
- **Regression handling on PR #397:** the command processor is included in the production ABI self-check and the existing deterministic host regression workflow compiles the core. No new `#[cfg(test)]` cases are added in this phase, preserving the current development instruction to prioritize runtime integration over expanding tests. Exact-head CI must pass before merge.
- **Open PR #395:** UFS read-path changes remain based on old staging `52762de8`; compare reports three commits ahead and one behind, so it is diverged and non-mergeable. Do not merge as-is. Its source changes overlap the newer Phase 3.65.1 path and must be reconciled/cherry-picked selectively onto current staging only if a source-level diff proves unique behavior remains.
- **APK artifacts:** run `51292723316` uploaded a verified ARM64 debug APK for PR #395; run `51296085275` uploaded one for PR #397's earlier head. New commit `a8438cbe` requires a fresh artifact if APK upload is part of the successful run.
- **Blockers:** no real NVN compute/draw launch decoder; no NVDRV path feeding this API; no complete Vulkan game renderer; no physical A059 validation. 1 MiB UFS chunk remains an unbenchmarked conservative policy, not a measured speedup.
- **Next phase after PR #397 merge:** connect real guest FIFO_DMA submissions through NVDRV/Horizon IPC to the process-owned Maxwell command processor, with bounded descriptor/command-buffer ownership and fence-safe resource retirement. Keep unsupported methods fail-closed and add end-to-end homebrew fixture regressions before claiming execution.


## Scheduled automation checkpoint — 2026-12-23 17:59 IST

- **Verified staging HEAD:** `7719037daf55ce37026e9f13b38bd95b3cdca27f` on `android/accelerated-integration-staging`. Git ref lookup confirms this exact SHA; do not use the repository default `master` branch.
- **Merged PR #400 / Phase 3.68:** guest-visible `nvdrv` SM GetService and CMIF Open/Ioctl/Close/Ioctl2 subset now shares the process-owned NvDrv manager with the Android title-session ABI. Bounded HIPC A/B mapped descriptors and process-scoped GPU-memory/Maxwell decoder access are connected. Unsupported receive-list/exchange/domain-input/transfer-memory handles, NvDrv Initialize, Ioctl3 and other device paths remain fail-closed.
- **PR #400 merge commit:** `7719037daf55ce37026e9f13b38bd95b3cdca27f`; merged 2026-12-23 11:30 UTC. [PR #400](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/400).
- **Post-merge staging workflow #4587:** run `51331295136` completed successfully on the exact staging SHA. Rust deterministic host regression suite, production Rust library, host static library, shader compiler, Android ARM64 core, NativeActivity build and APK packaging/manifest verification all passed. [Workflow #4587](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/actions/runs/51331295136).
- **Verified APK artifact:** `peanuts-atmosphere-debug-apk-arm64`, 3,979,999 bytes, SHA-256 `29c4427d4829010d21aaa99da07d4635e6d1928f4180218a4b8efb7f967935cf`, expires 2026-12-30. This is a build artifact, not evidence of physical A059 execution.
- **Open PRs requiring caution:** #398 remains open against stale base despite Phase 3.68 porting its needed behavior; do not merge it. #395 remains stale and overlaps newer UFS work; do not merge without a source-level selective reconciliation. Older historical PRs are not current milestones.
- **Phase 3.69 branch observation:** `rust/phase-3.69-transfer-memory-nvdrv-initialize` exists, and its latest observed workflow used the same staging SHA `7719037d...`; no open Phase 3.69 PR or distinct implementation commit was found in this run. Treat it as a placeholder/validation branch, not delivered functionality.
- **GPU boundary:** GPFIFO2 entry validation and Maxwell FIFO_DMA decode are CPU-side only. The NvDrv implementation explicitly returns `NotSupported` after decode because no real Vulkan graphics queue, syncpoint/fence execution and render-target path exists. Do not translate decode success into GPU completion.
- **Next phase:** implement transfer-memory semantics only after auditing Horizon SVC 0x13/0x14, guest handle ownership and exact NvDrv Initialize ABI against source-backed references. Add generation-safe guest transfer-memory object ownership, map/unmap rollback and bounded sizes; integrate with HIPC descriptor/handle parsing only for the verified subset. Keep unsupported forms fail-closed. Add deterministic host regressions, then require exact-head Rust/native/Android CI and post-merge staging CI.
- **Research evidence:** the user's Deep Research final report was not verifiably available in this run. Transfer-memory ABI details remain repository/upstream-source research-dependent; do not guess them.
- **Device policy:** Nothing Phone 3a A059 / Snapdragon 7s Gen 3 / Adreno 810 / Android 17 API 37 / arm64-v8a; preserve the 4 GiB hard guest ceiling, UFS 2.2 bounded sequential reads, native guest resolution and native frame cadence. No physical gameplay, thermal or sustained performance measurement was performed.

## Coordinated integration effort — 2026-12-23

- **Feature branch:** `rust/phase-3.69-3.77-coordinated-runtime-integration`, created from the verified post-PR-401 staging commit `b265f6d0af55f1557d05dfbe0666dd4f04935629`.
- **Transfer-memory foundation:** added a typed process-owned transfer-memory handle, a generation-qualified `GuestMemoryRegionIdentity` snapshot, bounded SVC 0x15 creation, exact handle resolution, alias lifetime tracking and process-teardown retirement. A stale/unmapped/replaced backing region is rejected.
- **HIPC/NvDrv integration:** bounded copy/move handle descriptor parsing is now present; only the two-copy-handle NvDrv Initialize form is accepted. `sm::GetService("nvdrv")` now resolves to the existing process-owned NvDrv service. Initialize accepts the current-process pseudo handle or a validated same-process typed handle, verifies the transfer-memory handle and bounded size, and retains the exact capability in the per-process NvDrv manager.
- **Cleanup ordering:** coordinator teardown still calls NvDrv `close_all` before GPU-VA/address-space release. Once GPU cleanup succeeds and the process is terminal, remaining transfer-memory aliases are invalidated before address-space destruction. Failed NvDrv cleanup remains retryable.
- **Exact boundary:** this does not implement SVC 0x51/0x52 transfer-memory alias mapping, complete HIPC receive-list/exchange/domain-object or asynchronous transport, NvDrv Ioctl3, event/query services, full nvhost syncpoint completion, or actual graphics execution. NvDrv GPFIFO2 continues to return `NotSupported` after safe CPU-side decode; no fake GPU completion is reported.
- **Regression coverage:** added deterministic parser, transfer-memory identity/alias/teardown and NvDrv initialization regressions. Exact-head CI is required before merge.
- **Remaining coordinated roadmap:** real Vulkan graphics queue/frame submission and presentation; broad Maxwell/NVN shader translation, textures, render/depth targets, descriptors and graphics pipelines; complete NSO/ZBIC/MOD0/relocation/RomFS/title loading; remaining AArch64/Horizon SVC and scheduler semantics; full HID/HID:sys and TIPC/async IPC; native audio; connected Android title launcher/UI/SAF; pooled Vulkan memory and A059 storage/GPU/thermal measurements.
- **Device constraints remain:** Nothing Phone 3a A059 / Snapdragon 7s Gen 3 / Adreno 810 / Android 17 API 37 / arm64-v8a; retain the 4 GiB hard guest ceiling (current title budget remains 1 GiB by default), bounded UFS 2.2 reads, native resolution and native frame cadence. Hosted CI does not prove device execution, game compatibility or performance.

## Coordinated roadmap PR update — 2026-12-23

- **Umbrella PR:** [#402](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/pull/402), draft, targeting `android/accelerated-integration-staging`. Feature branch: `rust/phase-3.69-3.77-coordinated-runtime-integration`; base commit: `b265f6d0af55f1557d05dfbe0666dd4f04935629` (post-PR #401 staging).
- **Phase 3.69 foundation:** typed process-owned transfer-memory handles; mapping-generation capture/revalidation independent of current local CPU permissions (including `Perm_None`); bounded SVC 0x15 creation; HIPC copy/move handle parsing with bounded capacities; SM lookup for `nvdrv`; guest NvDrv Initialize with current-process/same-process and transfer-memory capability checks.
- **Transfer-memory ownership correction:** Initialize duplicates and retains its own transfer-memory alias. Closing the guest's original handle does not invalidate the NvDrv-owned reference. Process teardown first runs NvDrv `close_all`; only after successful GPU/driver cleanup does the coordinator close the retained alias, then release the address space. Cleanup failures remain retryable.
- **UFS 2.2 read-path reconciliation from stale PR #395:** added the tested 1 MiB default NCA/CNMT hash helper and connected the production Program-NCA loader to it; forwarded exact reads through encrypted NCA-CTR, XCI content/range and CNMT-hash-matched NCA views; removed nested redundant identity checks where the backing positional exact-read already validates before/after I/O; retained stale-source checks for zero-length CTR reads and output zeroization on decryption/read failure; restored bounded Maxwell shader-context validation regressions. Existing staging PFS0/plain-NCA/HFS0 exact-read wrappers were retained. This remains a bounded memory/read policy, not a measured device speedup.
- **Regression additions:** transfer-memory generation/alias/teardown tests; bounded HIPC copied-handle parser tests; NvDrv Initialize validation and retained-copy lifetime test; deterministic 1 MiB sequential hash/read-count test; Maxwell shader-context invocation/resource/SoA regression cases.
- **Still not implemented by this PR:** transfer-memory alias map/unmap SVCs 0x51/0x52; full HIPC receive-list/exchange/domain-object, TIPC and async IPC; NvDrv Ioctl3/event/query services; nvhost syncpoint/fence completion; real GPFIFO-to-Vulkan graphics execution; Maxwell/NVN shader coverage beyond the diagnostic FADD path; textures, render/depth targets, descriptors, full graphics pipelines and a guest-driven acquire/record/submit/present loop; complete ZBIC/compressed NSO/MOD0/relocations/RomFS/title graph; full AArch64/Horizon semantics; full HID/HID:sys, native audio and a production Rust Android title launcher.
- **CI:** exact-head unified Rust/native/Android/NativeActivity/APK validation is required on the final PR head. Earlier runs on superseded commits were cancelled while source was changing and must not be counted as final evidence.
- **Device constraints:** preserve the 4 GiB hard guest ceiling, 1 GiB default logical title budget, bounded 1 MiB UFS chunk, native resolution and native game frame cadence. No physical A059 execution, game compatibility, sustained GPU, thermal or throughput result is claimed.

## Rust NativeActivity Vulkan frame-loop integration — 2026-12-23

- **Commit:** [b3671ccf216c6039ed0a19b67022849b655f4fd3](https://github.com/kunalbuddhewar0235-sudo/Atmosphere/commit/b3671ccf216c6039ed0a19b67022849b655f4fd3).
- **Connected path:** Rust NativeActivity now drives swapchain image acquire, a clear-only color render pass, command-buffer recording, graphics-queue submit, fence wait, per-image render-finished semaphore and FIFO presentation. OUT_OF_DATE/SUBOPTIMAL results recreate the swapchain at the Android surface extent.
- **Synchronization correction:** single frame in flight bounds transient resources. Render-finished semaphores are indexed by swapchain image and are not reused until that image is acquired again. If recording or submit fails after acquire, the device is idled and both the acquire semaphore and fence are replaced, preventing reuse of a signaled binary semaphore or wait on an unsignaled fence. The external render-pass dependency starts at TOP_OF_PIPE before the first-use image transition.
- **Scope boundary:** this is an actual Vulkan presentation loop, but it clears the swapchain only. It does not execute guest Maxwell/NVN draw commands or replace the Kotlin MainActivity launcher. The production Activity already forwards controller and touch input through the Rust title-session/HID path; the Rust NativeActivity remains a preview shell.
- **Exact-head CI:** run 51363402380 passed the deterministic host suite, Rust production build, host static library, shader compiler, Android ARM64 Rust core and NativeActivity ARM64 link/entry-point checks. The separate complete APK assembly and packaged-library verification job was still running when this handoff was edited.
- **Remaining release blockers:** actual transfer-memory shared backing and SVC 0x51/0x52 map/unmap; full NvDrv event/status/shared-memory/Ioctl3 contract; validated GPFIFO-to-Vulkan graphics submission; Maxwell/NVN vertex/fragment shader translation, texture/sampler, depth/render-target, descriptor and pipeline binding; syncpoint/fence completion; production Rust launcher/session/SAF migration; broader Horizon/TIPC/audio/title support; and on-device A059 functional, memory, storage and sustained thermal validation. No gameplay-complete claim is made.
## Transfer-memory shared-backing integration — 2026-12-23

- **Implemented in the coordinated Phase 3.69–3.77 branch:** SVC 0x51 MapTransferMemory and SVC 0x52 UnmapTransferMemory now route through the process-owned transfer-memory capability. The mapping validates the exact captured source-region generation, handle type, size, alignment and permission subset; unmap only accepts an exact alias and length.
- **Memory semantics:** GuestMemory backing pages now use shared, lazily committed page slots. Source and alias addresses observe writes in both directions without copying guest bytes. Sparse source pages remain sparse until first write; physical backing is charged once and released only after the final alias is removed.
- **Revision coherence:** writes to a shared page increment the write revision for every region aliasing the touched backing page, preserving invalidation for GPU upload snapshots and exclusive-monitor consumers.
- **Clone semantics:** a cloned address space deep-copies its bytes and backing slots while retaining alias relationships inside that clone. It does not share mutable pages with the original address space.
- **Performance guard:** unique-page writes keep a direct path without scanning every mapped region; alias revision fan-out is performed only when a touched page is actually shared. Locking protects cross-alias visibility. This has not yet been benchmarked on the A059.
- **NvDrv/GPU connection:** the new aliases are part of the same process-owned GuestMemory consumed by ProcessNvDrvMemoryApi; existing GPU-VA reads can therefore resolve mapped alias addresses without a second copy or a separate shadow store. This does not add GPU execution.
- **Validation status:** source changes are prepared on the PR branch; exact-head host/Android/NativeActivity/APK CI is pending. No new tests were added or removed in this change; existing workflow validation must pass before merging.
- **Still blocked:** guest GPFIFO remains CPU-decode-only and returns NotSupported; there is no guest-driven Maxwell/NVN graphics pipeline, shader translation, texture/render-target/descriptor stack, syncpoint completion or gameplay-ready frame. No A059 on-device, native-resolution frame-pacing, storage-throughput or sustained thermal results are claimed.

## Priority 1 Maxwell-to-Vulkan graphics pipeline bring-up — 2026-12-23

- **Branch:** `rust/priority-1-vulkan-draw-pipeline`, created from `rust/priority-1-guest-gpu-execution` (`7bbcc43f`), targeting `android/accelerated-integration-staging` (includes PR #402 foundation commits).
- **Pre-existing fixes on `rust/priority-1-guest-gpu-execution`:**
  - Fixed 3 `E0015` const-fn errors in `maxwell_guest_shader_program::abi_self_check` (`matches!` instead of non-const `Option<ShaderStage>` `==`).
  - Fixed `maxwell_vulkan_draw_description::abi_self_check` expected sizes (`64` bytes for `MaxwellVulkanVertexBinding` and `MaxwellVulkanIndexBinding`, matching the 24-byte `GuestGpuBufferIdentity` layout).
  - Updated `maxwell_vulkan_draw_description::tests::rejects_unmapped_index_data_and_unsupported_vertex_inputs` to test both missing-divisor (`InvalidVertexStream`) and valid-divisor (`InstancedVertexStreamUnsupported`).
- **New Rust graphics layers:**
  - `maxwell_graphics_spirv.rs`: emits validated SPIR-V 1.3 bootstrap vertex (`location 0 vec3`, `location 1 vec4` -> `BuiltIn Position`, `location 0 vec4`) and fragment (`OriginUpperLeft`, passthrough `vec4` color) modules using the shared `SpirvShaderModule` contract. Explicitly NOT a full Switch GM20B shader translator.
  - `maxwell_vulkan_graphics_pipeline.rs`: exhaustive `BackendVertexFormat` (all 50 variants) and `BackendTopology` mappings, capability-gated `UINT8` index / `TriangleFan` checks, device-limit validation, bounded 16 MiB generation/revision-verified staging buffer upload, SHA-256 pipeline cache keying (bounded to 64 pipelines), dynamic viewport/scissor (`Adreno 810` TBDR resize-friendly), `VulkanGraphicsDrawExecutor` using `ash`, and `MaxwellBringupTriangleFixture` decoding raw Maxwell B197 FIFO_DMA pushbuffer words end-to-end.
  - `ash_vulkan_device.rs`: stores `GraphicsDeviceLimits`, factors `present_frame_with_recorder`, exposes `create_graphics_draw_executor` and `present_graphics_draws` reusing the single-frame-in-flight fence/semaphore recovery path.
  - `peanuts-android-shell/src/lib.rs`: owns `VulkanGraphicsDrawExecutor` and decoded bring-up draw batch with safe drop order (destroyed before `VkDevice` and `NativeWindow`), clears pipelines only after `create_or_resize_swapchain` waits for device idle, and renders the Maxwell-decoded indexed RGB triangle instead of clear-only when initialized.
- **Validation:** host `cargo test --manifest-path rust/peanuts-graphics-core/Cargo.toml --locked --lib` passed (`1017 passed; 0 failed`). GitHub Actions CI is required for `spirv-val`, `aarch64-linux-android` cross-builds (`libpeanuts_graphics_core.a`, `libpeanuts_android_shell.so`), and full ARM64 debug APK verification.
- **Agreed architecture & remaining gap to playable games:** pure-Rust CPU path (no new C++/Dynarmic dependency), minimal Android/Kotlin/manifest glue for install/SAF/`libadrenotools` Turnip loading while moving runtime and frame loop into `peanuts-android-shell`, Nothing Phone 3a A059 targets (`arm64-v8a` portable, Adreno 810 TBDR, 4 GiB hard guest ceiling, 1 MiB UFS 2.2 reads). Still required for playable games: full AArch64 ISA/JIT in Rust, complete Horizon kernel/SVCs/services/RomFS/audio, full Switch GM20B shader translator, textures/ASTC/render/depth targets/descriptors, `nvdrv` syncpoint completion, production Rust launcher/SAF/input cutover, and physical A059 validation with user-supplied keys/homebrew/games. No commercial-game playability or device performance result is claimed.
