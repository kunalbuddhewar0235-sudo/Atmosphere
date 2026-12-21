# Peanuts Atmosphere Rust Android shell

This crate is the experimental Rust-only Android application entry point.

## Current scope

- Builds as an Android `cdylib` named `libpeanuts_android_shell.so`.
- Uses `android-activity` with its `native-activity` backend.
- Exports the Rust-ABI `android_main(AndroidApp)` entry point.
- Polls NativeActivity lifecycle, native-window and input events on the Activity-owned thread.
- Exposes a small versioned C ABI function for packaging smoke checks.

## Not yet implemented

- No Vulkan/egui/winit UI is rendered yet.
- No Storage Access Framework (SAF) picker or JNI storage adapter is wired.
- NativeActivity has limited text input/IME support; keyboard-dependent UI is not ready.
- This crate is not yet the app's launcher. The existing MainActivity remains the production/diagnostic launcher. The shell is wired into the app's CMake packaging graph, but the complete APK build and physical-device launch have not yet been validated.

The manifest exposes the NativeActivity as a non-launcher preview component. The existing app launcher is intentionally preserved.

## Build and verification

From the repository root, the ARM64 library can be built with:

```sh
cargo ndk -t arm64-v8a --platform 28 \
  -o rust/peanuts-android-shell/target/jniLibs build \
  --manifest-path rust/peanuts-android-shell/Cargo.toml --locked
```

The Android Rust workflow checks that the output is an AArch64 shared object and that both `android_main` and `peanuts_android_shell_abi_version` are exported. This is a library cross-build, not a full APK or device launch test.
