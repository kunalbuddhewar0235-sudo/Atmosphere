# Peanuts Atmosphere — clean Rust rewrite

This is the clean Rust 1.101.0 rewrite workspace. It is independent of the
previous mixed-language application and its partial Rust bridges. New
implementation belongs here; existing C++, Kotlin, Java, JNI, and earlier Rust
code is reference/rollback material only.

## Architecture

- `peanuts-memory`: bounded guest mappings and lazy zero-filled pages.
- `peanuts-package`: bounded, zero-copy PFS0 metadata parsing.
- `peanuts-cpu`: fail-closed AArch64 interpreter foundation.
- `peanuts-runtime`: explicit title-session lifecycle and memory ownership.
- `peanuts-restart-android-app`: Rust NativeActivity entry point.

## Build

The repository-level `rust-toolchain.toml` pins Rust 1.101.0.

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo ndk -t arm64-v8a --platform 28 build --release -p peanuts-restart-android-app
```

The NativeActivity currently handles window lifecycle only. It is not yet the
complete emulator UI or production Vulkan/game-launch path. The CPU supports
only the instruction forms implemented and tested; all other instructions
fault closed.

Do not switch the installed app to this workspace until the full replacement
has real Rust implementations for all production paths, ARM64 APK and
lifecycle tests pass, and the old app is removed in the same final cutover.
A compiling NativeActivity scaffold is not a completed emulator.
