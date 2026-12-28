# Peanuts Atmosphere — clean Rust rewrite

This is the clean Rust rewrite workspace. The workspace pins Rust
1.102.0-beta.3 for reproducible prerelease validation; Rust 1.101.0 remains the
current stable compiler on 2026-12-28. The repository-level toolchain file is
kept unchanged for the legacy rollback application.

The workspace is independent of the previous mixed-language application.
Existing C++, Kotlin, Java, JNI, and earlier Rust code is reference/rollback
material only.

## Architecture

- \`peanuts-memory\`: bounded guest mappings and lazy zero-filled pages.
- \`peanuts-package\`: bounded, zero-copy PFS0/HFS0/XCI parsing and NCA2/NCA3
  metadata decryption/validation and CNMT parsing/content checks.
- \`peanuts-cpu\`: fail-closed AArch64 interpreter foundation.
- \`peanuts-runtime\`: explicit title-session lifecycle and memory ownership.
- \`peanuts-restart-android-app\`: Rust NativeActivity entry point.

## NCA coverage

The NCA module decrypts the 0xC00-byte NCA2/NCA3 metadata area with a supplied
32-byte AES-XTS header key, applies the documented Nintendo big-endian tweak
encoding, validates section byte ranges and section-header SHA-256 hashes, and
keeps section data borrowed from the source image. The Android target now
cross-compiles the memory, package, CPU, and runtime crates as direct app
dependencies, not just the NativeActivity shell.

It verifies the NCA fixed-key RSA-PSS header signature and the optional NPDM
signature when the caller supplies the relevant public trust keys. The CNMT
parser supports legacy and firmware-15+ PackagedContentInfo layouts and can
verify its trailing SHA-256 digest and referenced-file hashes. These hashes are
integrity checks, not publisher authentication by themselves.

The 0x40-byte NCA key area can now be decrypted with a caller-supplied,
firmware-derived 16-byte KAEK using AES-128-ECB. KAEK selection/derivation and
rights-ID title-key resolution remain caller responsibilities. AES-CTR/
AES-CTR-Ex section payload decryption, BKTR/sparse section mapping, and CNMT
type-specific extended-data interpretation remain unfinished. Header and NPDM trust keys, firmware
keys, and all other user key material are supplied by the runtime and are not
checked in.

## Build

From this directory:

\`\`\`sh
rustc --version
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo ndk -t arm64-v8a --platform 28 build --release -p peanuts-restart-android-app
\`\`\`

The NativeActivity currently handles window lifecycle only. It is not yet the
complete emulator UI or production Vulkan/game-launch path. The CPU supports
only the instruction forms implemented and tested; all other instructions
fault closed.

Do not switch the installed app to this workspace until the full replacement
has real Rust implementations for all production paths, ARM64 APK and
lifecycle tests pass, and the old app is removed in the same final cutover.
A compiling NativeActivity is not a completed emulator.
