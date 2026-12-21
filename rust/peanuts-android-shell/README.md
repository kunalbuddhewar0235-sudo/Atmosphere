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
- This crate is not yet the app's launcher. The existing MainActivity remains the production/diagnostic launcher until the Rust shell is built, packaged and tested on the Nothing Phone 3a.

The manifest exposes the NativeActivity as a non-launcher preview component. The existing app launcher is intentionally preserved.
