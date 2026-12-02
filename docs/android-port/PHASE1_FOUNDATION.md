# Android adaptation: Phase 1 foundation

Status: architecture and repository groundwork only. No Nintendo Switch firmware, bootloader, TrustZone, or device-specific kernel code is being repurposed for Android.

## Target device

- Device: Nothing Phone 3a
- SoC: Qualcomm Snapdragon 7s Gen 3
- GPU: Adreno 810
- ABI: Android ARM64 (arm64-v8a)
- Memory: 8 GB physical RAM (runtime budget must be measured; do not reserve all RAM)
- UI: landscape-first
- Graphics API: Vulkan, subject to runtime capability checks

## Architectural boundary

Atmosphère is Nintendo Switch custom firmware, not an Android emulator. Its repository is useful as a reference for Horizon OS behavior, IPC/service boundaries, filesystem behavior, and documented reverse-engineering work. Hardware-specific boot, secure-monitor, TrustZone, Tegra initialization, and Switch kernel code are not Android components and must not be linked into the Android application.

The Android application must be a separate host process using Android APIs. A future compatibility runtime may implement selected Horizon interfaces in userspace, subject to independent design, testing, and legal review.

## Phase 1 deliverables

1. Preserve upstream Atmosphère history and license notices.
2. Keep Android-specific work on this branch and outside upstream firmware directories.
3. Record the Android host/runtime boundary and target hardware assumptions.
4. Establish a module plan and validation gates before implementing emulation.
5. Do not claim game compatibility or performance until tested on-device.

## Proposed Android project layout

```
android/
  README.md
  app/                 # Android application shell (future)
  core/                # Runtime orchestration interfaces (future)
  horizon/             # Userspace compatibility interfaces (future)
  cpu/                 # ARM64 execution backend interface (future)
  gpu/                 # Vulkan renderer/backend interface (future)
  storage/             # User-selected content and save access (future)
  diagnostics/         # Logs, profiling and compatibility reports (future)
  docs/                # Design notes and test plans
```

These are planned module boundaries, not implemented modules.

## Component mapping and constraints

| Atmosphère area | Android research use | Not directly portable |
|---|---|---|
| Mesosphère | Horizon kernel semantics and syscall research | Switch kernel implementation |
| Stratosphère | Service and IPC behavior research | Switch sysmodules and privileged hooks |
| Fusée / Exosphère | Boot-chain and security architecture study only | Bootloader, secure monitor, TrustZone payloads |
| Thermosphère / emuMMC | Storage and redirection concepts | NAND/EL2 implementation |
| Troposphère | Application-level behavior and patches research | Switch process patches |

## Device optimization principles

- Query Vulkan capabilities at runtime; do not hard-code unsupported extensions.
- Prefer correctness and deterministic synchronization before performance tuning.
- Use bounded shader and pipeline caches with explicit eviction.
- Use Android lifecycle-aware resource management and user-mediated storage access.
- Profile CPU/GPU frame time, memory pressure, thermal state and battery drain.
- Do not overclock, bypass thermal protections, or assume a custom Adreno driver is stable.
- Use dynamic resolution only after a correct baseline renderer exists.

## Validation gates

- G1: repository branch and source provenance verified.
- G2: Android build toolchain and minimal app shell build successfully.
- G3: Vulkan capability report collected on target device.
- G4: service/IPC compatibility tests pass.
- G5: CPU and GPU backends pass correctness tests before game testing.

## Licensing and provenance

The upstream README identifies Atmosphère as GPL-2.0, with an explicitly described Nintendo exemption. Preserve LICENSE and existing copyright notices. Before distributing any derivative binary or source, review GPLv2 obligations, all bundled dependency licenses, and the scope of the upstream exemption. Do not assume the exemption applies to third-party code or independent Android modules.

## Current status

Phase 1 foundation branch created. This document records architecture and constraints only. No APK has been built, no emulator has been implemented, and no game has been tested.
