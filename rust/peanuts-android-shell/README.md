# Peanuts Atmosphere Rust Android shell

This crate is the experimental Rust-only Android application entry point.

## Current scope

- Builds as an Android `cdylib` named `libpeanuts_android_shell.so`.
- Uses `android-activity` with its `native-activity` backend.
- Exports the Rust-ABI `android_main(AndroidApp)` entry point.
- Polls NativeActivity lifecycle, native-window and input events on the Activity-owned thread.
- Creates a Rust-owned Vulkan instance, Android surface and device when a window becomes available.
- Selects an integrated-first Vulkan physical device with graphics, compute and presentation queues.
- Negotiates surface capabilities and creates a FIFO swapchain with owned image views; recreates it on window resize.
- Instantiates the Rust Ash buffer-memory backend.
- Exposes a small versioned C ABI function for packaging smoke checks.

## Not yet implemented

- No command buffers, render pass, descriptor/pipeline setup, queue submission, frame presentation or egui/winit UI is implemented yet; the swapchain is created and owned but no frames are submitted.
- The Vulkan bootstrap is built in CI but has not yet been launched on the Nothing Phone 3a; no device-specific compatibility claim is made.
- No Storage Access Framework (SAF) picker or JNI storage adapter is wired.
- NativeActivity has limited text input/IME support; keyboard-dependent UI is not ready.
- This crate is not yet the app's launcher. The existing MainActivity remains the production/diagnostic launcher. The shell is wired into the app's CMake packaging graph, but the complete APK build and physical-device launch have not yet been validated.

The manifest exposes the NativeActivity as a non-launcher preview component. The existing app launcher is intentionally preserved.

## Build and verification

Run the ARM64 build from this crate directory (Cargo-ndk runs metadata discovery
from the current working directory):

```sh
cd rust/peanuts-android-shell
cargo ndk -t arm64-v8a --platform 28 -o target/jniLibs build --locked
```

The Android Rust workflow checks that the output is an AArch64 shared object and that both `android_main` and `peanuts_android_shell_abi_version` are exported. This is a library cross-build, not a full APK or device launch test.
