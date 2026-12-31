# Peanuts graphics core

A Rust library crate containing the emulator's guest-memory, package/NCA, Horizon process and IPC, AArch64 interpreter, Maxwell shader translation, Vulkan memory and graphics-runtime foundations.

This crate is consumed by the Rust NativeActivity shell as an ordinary Rust dependency. It is built as an `rlib`; it does not produce a C/C++ static-library bridge. Vulkan device operations use the Rust `ash` API. No project-owned JNI or C ABI interface is exported from this crate.

The implementation remains an incremental emulator foundation. Unsupported guest instructions, Horizon services, NV driver operations, GPU commands, and title-loading cases must continue to fail closed until implemented with regression tests.
