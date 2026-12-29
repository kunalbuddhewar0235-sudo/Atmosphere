
# Peanuts Android shell (Rust)

This crate is the Rust `cdylib` entry point for Android's built-in `android.app.NativeActivity`. Its `android_main` entry point uses the Rust ABI expected by `android-activity`. No application-owned Java/Kotlin Activity, JNI bridge, Gradle project, CMake project, or C/C++ source is included.

The APK is assembled directly from an Android manifest and the Rust ARM64 shared library with Android SDK command-line tools. The manifest sets `android:hasCode="false"`; CI rejects every DEX, JVM class/JAR, and unexpected native-library payload. There is no Java/Kotlin source-generation or DEX compilation step.

The current shell retains the Rust Activity/window/Vulkan bring-up and guest draw diagnostics. A completed launcher UI, content-picker integration, and end-to-end title launch are not yet claimed.
