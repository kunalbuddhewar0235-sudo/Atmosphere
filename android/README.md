# Android adaptation workspace

This directory is a separate Android-oriented workspace within the Atmosphère fork.

Atmosphère itself is Nintendo Switch custom firmware. It is not an Android emulator and its bootloader, secure-monitor, TrustZone, Tegra hardware, and Switch-kernel components are not suitable for direct execution on Android.

The Android adaptation will be a distinct userspace application/runtime. Atmosphère is used as a reference for Horizon OS behavior and documented interfaces, not as a drop-in Android runtime.

## Target

- Nothing Phone 3a
- Snapdragon 7s Gen 3 / Adreno 810
- Android ARM64
- Vulkan backend (capability-gated)
- Landscape-first UI

## Planned modules

See [Phase 1 foundation](../docs/android-port/PHASE1_FOUNDATION.md) for the architecture, constraints, module plan, licensing notes, and validation gates.

No APK or game compatibility is claimed at this stage.
