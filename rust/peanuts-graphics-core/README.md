# Peanuts graphics core (Rust)

This crate is the first, deliberately small Rust integration boundary for the
existing Android application. It builds as an ARM64 Android static library and
exports a versioned C ABI consumed by `peanuts_vulkan`.

The crate currently contains only ABI and target sanity checks. It does not
replace the existing C++ Vulkan renderer, guest memory implementation, Horizon
runtime, or JNI lifecycle. Those components remain authoritative until later
Rust modules pass host regression, Android ARM64 build, and device validation.

## Host tests

```sh
cargo test --locked
```

## Android ARM64 build

With the Android NDK installed and `cargo-ndk` available:

```sh
cargo ndk -t arm64-v8a build --release --locked
```
