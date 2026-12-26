# Android memory and graphics architecture plan

**Assessment date:** 2026-12-26  
**Target:** Nothing Phone (3a), 8 GB variant, A059  
**Integration branch:** `rust/priority1-gpu-fence-retention-new-pr`  
**Active implementation gate:** Priority 1 — production guest GPU draw to presentation and fence/syncpoint completion.

This document separates upstream facts, Peanut policy targets, code already present, and work that is deliberately not claimed as complete.

## Executive decisions

1. Keep the Switch 1 guest memory model at 4 GiB DRAM with a 3,285 MiB logical ApplicationPool. The old 3.2 GiB and 800 MiB logical title restrictions have already been removed.
2. Do not interpret the 3,285 MiB guest ApplicationPool as a promise that an 8 GB Android process can keep 3,285 MiB resident. CPU guest backing, native Vulkan allocations, the driver, ROM mappings, caches and the Android shell must share a separately sampled host-resident budget.
3. Adopt selected Peanuts Native design ideas—versioned shader artifacts, disciplined pipeline-cache identity, bounded asynchronous prewarming, capture/replay validation, and completion-driven resource retirement. Do not replace the current Maxwell/NVN guest path with Peanuts Native's replay engine.
4. Do not implement a userspace ZRAM substitute. Android 17+ mmd owns the kernel ZRAM lifecycle and its maintenance policy. Peanut should react to memory pressure by trimming or evicting safe caches and declining new backing commitments.
5. Keep the Liquid Glass launcher, artwork browser, LayeredFS, cheat engine and other non-GPU features out of the active implementation until the Priority 1 end-to-end GPU gate is met.

## 1. Switch 4 GB-mode memory discipline

### Upstream facts

The audited Atmosphère-NX source revision is `5a18bc2f00f87a53d229c65d8060e29eeff40b17`.

| Switch memory item | Upstream value | Interpretation |
|---|---:|---|
| Standard Switch 1 DRAM | 4 GiB | Standard guest physical-memory model |
| Standard ApplicationPool | 3,285 MiB | Title allocation pool |
| Base AppletPool | 507 MiB | Separate applet/UI pool |
| AppletPool after 40 MiB extra-system adjustment | 467 MiB | Atmosphère 23+ configuration without KTrace subtraction |
| AppletPool after optional 16 MiB KTrace subtraction | 451 MiB | Tracing configuration |
| Early DRAM reservation | 384 KiB | Layout reservation |
| DRAM carveout alignment | 128 KiB | Layout alignment |
| FW 16+ non-secure SystemPool assertion | at least 0x2C04000 (44 MiB + 16 KiB) | A lower-bound assertion, not an exact computed pool size |

Atmosphère's 20.0.0 notes say the maximum applet-pool steal was reduced from 40 MiB to 14 MiB and describe a `memlet` helper that temporarily borrows memory while building RomFS. The 10 MiB limit below is therefore a stricter Peanut policy target, not an upstream Atmosphère constant.

References:
- [Atmosphère memory layout](https://github.com/Atmosphere-NX/Atmosphere/blob/5a18bc2f00f87a53d229c65d8060e29eeff40b17/libraries/libmesosphere/include/mesosphere/board/nintendo/nx/kern_k_memory_layout.hpp)
- [Atmosphère system memory control](https://github.com/Atmosphere-NX/Atmosphere/blob/5a18bc2f00f87a53d229c65d8060e29eeff40b17/libraries/libmesosphere/source/board/nintendo/nx/kern_k_system_control.cpp)
- [Atmosphère resource limits](https://github.com/Atmosphere-NX/Atmosphere/blob/5a18bc2f00f87a53d229c65d8060e29eeff40b17/libraries/libmesosphere/source/kern_k_resource_limit.cpp)
- [Atmosphère 20.0.0 change notes](https://github.com/Atmosphere-NX/Atmosphere/blob/master/docs/changelog.md)

### Peanut policy targets

The following are proposed host-side accounting classes. They are not a claim that Android literally has Horizon OS pools, and they must not be confused with the Switch's 507/467/451 MiB AppletPool.

| Peanut pool | Target | Ownership and admission rule |
|---|---:|---|
| Application | 3,285 MiB logical guest pool | Guest title mappings and execution only. App UI, overlay, mod tooling and background work must never consume this guest entitlement. |
| Applet / overlay | 16–40 MiB while a title is active | Launcher state, overlays, small decoded artwork and UI assets. Release blur surfaces and non-visible logos when gameplay starts. |
| System runtime | ~11.9 MiB core-overhead target | A measurement target, not a hard upstream value. Measure the actual runtime before enforcing it. |
| System mod/asset heap | 32 MiB maximum | Bounded redirected-asset, mod index and metadata heap; separate from the core-overhead target. |

**Temporary borrow policy:** one global outstanding borrow budget of at most 10 MiB, lent only by currently free Applet/System capacity. A borrow is represented by an owned lease; the lease releases its full reservation on every exit path, including errors and cancellation. Application memory is never a donor. The borrower must reserve capacity before work begins, and no partial allocation is published if reservation fails. This is the intended `memlet`-style contract; it is not yet implemented as a unified shared allocator.

Transient candidates include RomFS/mod index construction, package metadata tables and initial shader translation. Large jobs should stream or chunk work rather than exceed the temporary allowance. Do not hold the borrow across a frame loop.

### Current memory implementation

Already present in the Rust title memory model:

- 4 GiB guest DRAM and exact 3,285 MiB logical title ApplicationPool.
- Android ActivityManager-derived resident backing allowance, separate from the logical guest ceiling.
- Sparse 4 KiB page metadata, lazy page commitment, transactional writes and transfer-memory alias creation.
- A bounded 4 MiB recycled backing-page cache with pressure trimming.
- Low-memory refusal and a host reserve in the Android budget planner.

Known limitation: the native Vulkan guest-buffer manager is still initialized with a separate 1 GiB sub-budget. Vulkan images, descriptor allocations, pipeline objects, driver memory, runtime metadata and ROM mappings are also separate host consumers. The code does **not** yet have one aggregate resident-RSS ledger spanning guest CPU pages and every Vulkan resource. Removing the 1 GiB sub-budget before adding shared accounting would be unsafe.

### Shared-ledger implementation gate

Within Priority 1, the next memory-accounting step is to connect title guest-page commitments and native Vulkan allocations to one per-title host-resident accounting authority. It must:

- reserve before allocating backing;
- charge the actual Vulkan allocation requirement, not only the guest-visible size;
- preserve allocation-generation and GPU submission pins;
- never reclaim a resource with a prepared or in-flight submission;
- return charges only after actual release/fence completion;
- support fresh Android memory samples and downward pressure without revoking live mappings;
- keep the Switch logical ApplicationPool limit independent from Android resident backing.

Only after this shared accounting is tested should the current 1 GiB GPU sub-budget be replaced by a dynamically calculated share. Do not make a process-wide RSS cap claim until all significant native resource classes report to the same ledger.

## 2. Android memory pressure and ZRAM

Android Open Source Project documentation describes `mmd` on **Android 17 and higher**. It is a system daemon that configures ZRAM and runs maintenance through system-server requests. Initial swapping uses fast compression; idle pages may later be recompressed (for example with Zstandard) according to system policy.

This is not an app-level API for compressing arbitrary live emulator buffers. An ordinary application must not try to configure kernel ZRAM or duplicate the OS swap manager.

Peanut's intended integration is:

1. Continue using the ActivityManager memory sample for the title resident-backing planner. Use read-only `/proc/meminfo` observations only as supplemental diagnostics/fallback, not as a substitute for per-process limits.
2. Keep the NativeActivity MainEvent::LowMemory path fence-safe: it now retires the tracked frame before clearing pipeline caches, and retains those objects when fence completion cannot be proven. Add ComponentCallbacks2/onTrimMemory forwarding only where the separate Android UI Activity can reliably deliver it to Rust.
3. Trim unpinned recycled guest pages, invisible logo/cover caches, unused decoded metadata and safe stale shader artifacts first.
4. Evict Vulkan resources only after their cache lease and GPU fence prove they are no longer referenced.
5. Refuse new page commitments or allocations when the current sample cannot preserve the configured OS headroom.
6. If a future disk-backed cold-asset cache uses LZ4 or Zstandard, treat it as a bounded cache format—not anonymous-memory swap. Do not compress live guest pages, mapped GPU resources or fence-pinned buffers.

Dynamic fatal diagnostics are also a future policy: keep no crash framebuffer allocated at idle; create a small diagnostic surface only on the fatal path, and release it after exporting the report. Current bounded logging is not equivalent to a full `erpt` implementation.

Reference: [Android Memory Management Daemon (mmd)](https://source.android.com/docs/core/perf/mmd).

## 3. Peanuts Native graphics and shader audit

Audited repository: [igawa6/peanuts-native](https://github.com/igawa6/peanuts-native), latest inspected commit `075173975b2d06fda1cf72c465c8d3d70d5a3538` (2026-12-26).

### Architectural difference

Peanuts Native rewrites game ARM64 code to run on the Android CPU, intercepts NVN, records commands and replays those records as Vulkan. It translates Maxwell shaders to Vulkan SPIR-V before execution through its Ryujinx-derived translation toolchain. Our project is building an emulator/HLE path: it must decode guest GPU submissions, stage guest state and resources, translate supported Maxwell shader instructions, and execute the resulting draw using Vulkan. Its replay engine is therefore not a drop-in replacement for our Maxwell command processor or guest memory model.

### Techniques worth adopting

| Technique | Peanut status | Decision |
|---|---|---|
| Versioned translation-chain identity and explicit shader ABI | Our code has deterministic shader and pipeline cache keys; the complete translated-artifact chain/version model is not yet equivalent | Adopt the compatibility/versioning discipline when the broader shader translator is integrated |
| Prebuilt, compressed SPIR-V modules | Current code emits a supported GM20B subset and creates Vulkan shader modules at runtime | Adopt a validated, per-shader artifact cache only when module ABI and compiler chain are versioned |
| Persistent Vulkan pipeline cache | Android shell already loads/saves a Vulkan pipeline cache | Keep ours; harden cache identity against driver/device/cache-UUID mismatches if not already guaranteed by the backend |
| Profile-seeded pipeline prewarming | Not equivalent in current code | Add only after measuring the active A059 workload; prewarm a bounded working set |
| Capture/replay frame comparison | Not equivalent in current end-to-end fixture yet | Adopt as a Priority 1 validation tool for deterministic guest draws |
| Completion-thread / timeline-semaphore resource retirement | Our path already retains resources and gates completion on real fence success | Keep our fence authority and guest syncpoint semantics; adopt no shortcut that signals guest work early |
| Placed guest memory via `VK_EXT_map_memory_placed` | Optional extension and different address-space assumptions | Evaluate only after runtime extension/feature checks and A059 validation; never assume support |

The inspected Peanuts Native Android shader notes report a 24,034-module Donkey Kong Bananza library with 364.5 MB compressed/library storage and 1.82 GB of SPIR-V source modules. They also describe shader-module preparation reaching 1.2 GiB for Super Mario Odyssey while only a few hundred modules are used by a session. Its README recommends 12 GB RAM and its cited device validation is on Adreno 740 and Mali hardware, not our 8 GB Adreno 810 target. This is a strong reason to use its cache/versioning ideas but not its unbounded/prewarm-all approach.

**License boundary:** Peanuts Native is GPL-3.0-or-later; the current graphics-core crate is GPL-2.0-only. This audit transfers architectural ideas only. Do not copy or port its source files into this repository without an explicit license-compatibility decision.

### Current renderer strengths and limits

Already present in our Rust renderer:

- deterministic SHA-256 pipeline keys incorporating shader digests and graphics state;
- bounded caches (64 graphics pipelines, 128 guest shader modules and 64 descriptor-set layouts);
- bounded per-frame descriptor pools and a 16 MiB draw-upload staging ceiling;
- persistent Vulkan pipeline-cache load/save in the Android shell;
- dynamic viewport/scissor to avoid resize-triggered pipeline rebuilds;
- generation-checked native GPU buffers and fence-retained submission resources.

The actual shader compiler is still a limited GM20B instruction subset. It is not yet the broad production translation coverage documented by Peanuts Native. Do not call it equivalent. Priority 1 still requires one lawful synthetic guest draw to traverse real NvDrv ingress, Maxwell staging, Vulkan recording, queue submission, swapchain present, a successful real fence wait, resource retirement and guest syncpoint completion in a single production trace.

## 4. Nothing Phone (3a) target constraints

Nothing's India specification lists a 6.77-inch AMOLED display at **1084 × 2392**, 10-bit colour and adaptive refresh up to 120 Hz. It lists the Snapdragon 7s Gen 3 as a 4 nm, eight-core processor with up to 2.5 GHz. The device's advertised 120 Hz display is a maximum/adaptive refresh capability, not a guarantee that every app frame will be rendered at 120 FPS.

### Aspect-ratio and viewport rule

Use the actual surface size at runtime and compute the largest centered exact 16:9 viewport; never stretch or crop guest content. Clear the remaining surface to pure black.

For the published 1084 × 2392 panel dimensions, integer 16:9 examples are:

- Landscape: 1920 × 1080 inside a 2392 × 1084 surface, centered with black bars.
- Portrait: 1072 × 603 inside a 1084 × 2392 surface, centered with black bars. This is the largest convenient even-width integer viewport that keeps exactly 16:9 pixels. 1080 × 608 is close, but its ratio is not exactly 16:9.

Menus, modals, touch mapping and overlays must use the same logical 16:9 canvas and viewport transform. Device cutouts/system insets must be accounted for before centering. Do not hardcode the physical dimensions for all Android devices.

### Pacing and GPU work

- Use display callbacks/frame deadlines and Android surface frame-rate hints where the window/surface owner can apply them. These are scheduling hints, not a promise of zero dropped frames.
- Preserve game-native frame cadence. A 120 Hz UI animation target must not unlock or force a game to 120 FPS.
- Pause/release UI blur and transient offscreen surfaces during gameplay. Prefer a small downsampled blur pass only when the UI is visible.
- Query Vulkan format, colour-space and extension support before enabling HDR/10-bit swapchain paths.
- Keep pipeline creation asynchronous and bounded. Do not compile every shader or prewarm every pipeline at title startup.
- The shell already discovers CPU clusters dynamically by reading each available cpuinfo_max_freq, then attempts to constrain the NativeActivity emulation/render thread to CPUs at least 80% of the highest frequency. This should select the four A720-class cores on the target when sysfs exposes that topology, but it has not been verified on a physical A059. Worker jobs are not yet explicitly dispatched to efficiency cores. Do not hard-code CPU indices or force optional ARM features globally; use runtime feature detection and thermal measurements.
- Run cold I/O, logo decoding and non-urgent preparation at low priority; avoid main/render-thread decompression and UFS random-read storms.
- Turnip/custom-driver loading remains optional. Select a driver only after checking device/driver identity and validating the actual render path; do not assume Turnip is faster than the vendor driver.

## 5. UI and game-art direction (deferred)

The current Android NativeActivity shell owns Vulkan presentation, but the full launcher/library UI and SAF/document selection remain separate Android integration surfaces. A full Rust Liquid Glass launcher is not currently present.

After Priority 1, the intended UI direction is a restrained glass treatment: low-radius/downsampled blur, translucent surfaces, subtle highlight edges and frame-paced motion. Blur must be disabled or released during active gameplay. 120 Hz is an upper target only when the display mode and workload sustain it; zero dropped frames cannot be guaranteed.

Extract title names and official title icons from user-owned package metadata (NACP/control data) and user-supplied artwork. Decode asynchronously and maintain a byte-bounded Applet/UI cache with mipmaps/downscaling. Never fetch or bundle commercial game art from a third party. All title cards, launch splash, menus, modals and overlays must fit the centered 16:9 canvas and leave unused display area black.

This UI work remains deferred while Priority 1 is the only active priority.

## 6. Build configuration and upstream sync

The repository does not expose a single top-level Cargo workspace manifest; the Rust crates have their own manifests and lockfiles. No separate target Rust repository URL was supplied. The Android shell pins `android-activity 0.6.2` and `ash 0.38`; the graphics core uses `aes 0.9.4`, `ash 0.38`, `rsa 0.10` and `zeroize 1.9.2`. Dependency refresh should be a separate lockfile-reviewed change with Android ARM64 CI, not an unverified bulk update.

Release profiles now explicitly request `opt-level = 3`, `lto = "fat"`, `codegen-units = 1` and `panic = "abort"`. Fat LTO can increase link-time memory and duration; the exact Android release workflow must verify it. No global `target-cpu` or optional ISA feature is forced because the target build must remain safe across Android devices and CPU feature availability must be detected.

## 7. Work actually changed in this pass

- Explicitly set the graphics-core and Android-shell release profile to opt-level 3 / fat LTO / one codegen unit / panic abort.
- Fence-gated Vulkan pipeline-cache trimming on Android NativeActivity LowMemory events; an unproven or failed fence keeps potentially referenced pipelines alive.
- Corrected an obsolete renderer comment that still described the removed 3.2 GiB guest ceiling. The 16 MiB draw-batch staging limit is a separate transient upload bound.
- Added this audit/architecture record.
- No userspace LZ4/Zstandard swap layer, shared three-pool allocator, memlet lease manager, full Liquid Glass UI, 16:9 surface lock, LayeredFS, cheat engine, or erpt implementation is claimed as delivered.
- No physical A059 performance, RAM-pressure, HDR, 120 FPS or gameplay test was run in this pass.

## 8. Verification gate

The new exact-head commit must pass the repository's Rust host tests, graphics-core/Android ARM64 build, NativeActivity link/entry-point checks and full Android release build/package checks. A successful CI result still proves only compilation/tests/packaging. The physical A059 draw/present/fence/syncpoint fixture and sustained memory/thermal measurements remain separate gates.

PR #454 must stay draft until the production guest fixture and exact-head CI pass, then be merged only with post-merge staging CI success.
