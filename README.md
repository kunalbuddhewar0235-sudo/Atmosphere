# Peanuts Atmosphere — Rust-only restart

This branch is a clean restart of the emulator application. The tracked application, runtime, graphics, CPU, IPC, package, and build sources are Rust. The branch intentionally does not include the previous Kotlin/Java launcher, C/C++ source trees, Gradle/CMake build, or project-owned JNI/C-ABI bridge.

## Compiler

The repository pins the moving Rust **beta** channel in `rust-toolchain.toml`. On 2026-12-29, the official Rust Forge identifies the beta train as Rust 1.102; Rust 1.101 became stable on 2026-12-24. CI checks that the compiler is from the beta channel.

## Architecture

- `peanuts-graphics-core`: Rust guest memory, package/NCA metadata, Horizon IPC/services, AArch64 interpreter, Maxwell shader/graphics translation, Vulkan memory and device logic.
- `peanuts-android-shell`: Rust `cdylib` NativeActivity entry point. It uses Android's built-in NativeActivity through the Rust `android-activity` crate; this does not require an application-owned Java or Kotlin Activity.
- Vulkan access is through the Rust `ash` API. The former C++-renderer bridge module and Rust-to-C ABI exports have been removed.

## Non-negotiable source policy

No project-owned Kotlin, Java, C, C++, JNI export bridge, or C-ABI bridge is allowed. Do not add Gradle or CMake application builds. CI audits tracked file extensions and Rust sources for foreign-language bridge declarations.

The Android platform's NativeActivity entry point is the Rust-ABI `android_main` required by the Rust Android glue crate; it is not a JNI or C-ABI bridge.

## Validation boundary

This branch is the Rust-only application foundation, not a claim that the entire Switch emulator is complete. Host tests and Android ARM64 Rust compilation are the first acceptance gates. Full launcher UI, content-provider/file-picker flow, complete Horizon services, CPU/JIT coverage, and end-to-end game execution remain implementation work. No APK from the previous mixed-language build is considered valid for this branch.
