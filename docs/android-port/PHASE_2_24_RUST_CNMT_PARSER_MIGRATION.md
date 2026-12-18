# Phase 2.24 — migrate CNMT structural parsing into Rust

## Goal

Begin moving the portable content/runtime implementation toward Rust without
changing Android UI or breaking the established package-inspection API. This
phase replaces the CNMT structural parsing algorithm with a Rust implementation
and keeps the existing C++ `CnmtReader` interface as a narrow compatibility
adapter.

## Implementation

- Add the allocation-free Rust `cnmt` module to
  `rust/peanuts-graphics-core`.
- Expose a stable C ABI with fixed-layout summary/content/content-meta records.
- Keep all input/output memory caller-owned; Rust retains no pointer.
- Use checked arithmetic for all variable-length CNMT offsets and enforce the
  existing 16 MiB size and 4,096-record limits.
- Support a sizing pass followed by a fill pass. If output capacity is too
  small, Rust reports exact required counts and leaves record arrays untouched.
- Preserve current parser semantics: parse the 0x20-byte header, preserve
  extended-data size as opaque metadata, parse 0x38-byte packaged-content
  records and 0x10-byte content-meta records, and reserve the final 0x20 bytes
  as the trailing digest.
- Keep digest verification a separate explicit gate. A structurally valid CNMT
  does not imply the trailing digest has been verified.

## Adapter and build integration

The C++ `CnmtReader::parse` API remains in place so existing NCA Meta reader
and package-inspection callers do not need a simultaneous rewrite. It performs
an initial Rust sizing pass, allocates exact-size result vectors, invokes Rust
to fill them, and converts the fixed-layout records to the existing C++ data
types.

The unified CI workflow now links the Rust static library into the standalone
C++ regression executables that compile `switch_cnmt_reader.cpp`. Android
CMake already links the Rust graphics-core static library into the production
ARM64 JNI/Vulkan library.

## Validation gates

- Rust unit tests cover successful header/record extraction, u40 content sizes,
  opaque extended data, the digest-present/unverified distinction, capacity
  queries, no-partial-write behavior, short files, oversized files and invalid
  record layouts.
- Existing C++ CNMT reader, extended-header and NCA Meta reader regression tests
  continue to exercise the compatibility adapter against their established
  fixtures.
- Unified CI must pass the Rust host tests, linked C++ regression suite,
  Android unit tests, lint and ARM64 APK build before merge.

## Scope and remaining work

This is not yet a Rust-only app. The C++ adapter, NCA header/signature and
section cryptography, package readers, JNI bridge, Vulkan renderer and Android
UI remain in place. The migration sequence should continue with portable
container parsing and package catalog validation, then NCA metadata/crypto
primitives with explicit key wiping and source-verified semantics. Android
Storage Access Framework and lifecycle handling remain at the platform edge.
The Vulkan resource lifetime/queue ownership migration must preserve device
and fence correctness; Rust should own policy/state before any Vulkan handles
are moved.

No device-wide test campaign is started in this phase. It remains deferred
until the application's full implementation is ready.
