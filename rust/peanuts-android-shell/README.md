# Peanuts Android shell (Rust)

This crate is the Rust `cdylib` entry point for Android's built-in NativeActivity. Its `android_main` entry point uses the Rust ABI expected by `android-activity`. No application-owned Java/Kotlin Activity, JNI bridge, Gradle project, or C/C++ source is included.

The current shell retains the Rust Activity/window/Vulkan bring-up and guest draw diagnostics. A completed launcher UI, content-picker integration, and end-to-end title launch are not yet claimed.

## APK packaging

The Android APK is packaged directly from this Cargo crate with `cargo-apk2`, targeting the platform's built-in `android.app.NativeActivity`. No Gradle project, JVM source directory, Java Activity, or Kotlin Activity is configured. CI rejects DEX, JVM class/JAR payloads, and unexpected native libraries in the APK.

The Rust shell is currently a diagnostic NativeActivity/Vulkan bring-up, not a completed emulator launcher. The package step proves pure-Rust application packaging and ARM64 library linkage; it does not claim game boot or complete Horizon service coverage.
