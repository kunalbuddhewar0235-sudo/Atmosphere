# Peanuts Android shell (Rust)

This crate is the Rust `cdylib` entry point for Android's built-in NativeActivity. Its `android_main` entry point uses the Rust ABI expected by `android-activity`. No application-owned Java/Kotlin Activity, JNI bridge, Gradle project, or C/C++ source is included.

The current shell retains the Rust Activity/window/Vulkan bring-up and guest draw diagnostics. A completed launcher UI, content-picker integration, and end-to-end title launch are not yet claimed.
