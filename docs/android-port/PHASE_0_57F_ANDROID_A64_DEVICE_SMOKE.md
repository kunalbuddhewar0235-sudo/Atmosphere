# Phase 0.57F — Android ARM64 Dynarmic device smoke test

## Purpose

Provide a standalone Android ARM64 APK that executes the Phase 0.57E synthetic AArch64 guest instruction tests on the actual Android device CPU. The diagnostic is isolated from the production Vulkan app and does not change the Vulkan JNI library or renderer.

## Device-side coverage

The app runs the production `dynarmic_a64_adapter.cpp` and `mapped_guest_address_space.cpp` sources with the same pinned Dynarmic revision as the Android build. It reports three test groups:

1. Execute MOVZ, STR, ADD and SVC; verify the SVC exit, post-instruction PC, register values, stack pointer, guest memory write, and thread state save/restore.
2. Rewrite executable guest code, invalidate the Dynarmic JIT cache, rerun, and verify the new instruction result.
3. Verify execute-permission faults and unmapped guest LDR/STR faults report the expected addresses.

The UI runs the tests at launch and provides a button to repeat them. Results are displayed on screen.

## Build and artifact

Both Android CI workflows build `:cpu-smoke:assembleDebug` and verify that the APK contains `lib/arm64-v8a/libpeanuts_cpu_smoke.so`. The APK is uploaded separately as `peanuts-atmosphere-a64-device-smoke`.

## Manual device validation

1. Download the `peanuts-atmosphere-a64-device-smoke` artifact from a successful GitHub Actions run.
2. Install `cpu-smoke/build/outputs/apk/debug/cpu-smoke-debug.apk` on the Nothing Phone 3a (ARM64).
3. Open **Peanuts A64 Device Smoke** and wait for all three test groups to finish.
4. Confirm the screen reports `RESULT: 3/3 test groups passed`; capture the screen and share it with the project logs.

A successful APK build is not device execution evidence. Phase 0.57F is not complete until the test has actually run on the target device.

## Scope limits

- This is a controlled synthetic guest-code test, not Switch firmware or a game.
- SVC is reported as an exit; Horizon SVC services are not implemented.
- Exclusive/atomic monitor semantics, Horizon process loading, scheduling, exception delivery, GPU submission and game compatibility remain out of scope.
- No CPU performance or native game-FPS claim is made.
