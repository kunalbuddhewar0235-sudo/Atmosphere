# Phase 2.27 — migrate CNMT extended-header dispatcher into Rust

## Goal

Continue replacing existing C++ content-parser algorithms with Rust. This
phase moves the packaged-CNMT type-specific extended-header dispatcher into
the Rust core while preserving the C++ reader API as a compatibility adapter.

## Migrated behavior

- Reconcile the raw CNMT type, extended-header size and record counts with the
  already parsed CNMT summary.
- Recompute the end of the extended header, content records and content-meta
  records with checked arithmetic, then bound opaque extended data before the
  trailing digest.
- Preserve Application, Patch, AddOnContent, Delta and SystemUpdate header
  layouts and output fields.
- Validate declared extended-data sizes and the SystemUpdate version 1/2
  variation tables, including per-variation flags and aggregate metadata count.
- Delegate PatchMetaExtendedData directly to the Rust-owned Phase 2.26 parser.
- Preserve existing error codes and partial metadata returned on validation
  errors.
- Keep unknown content-meta types opaque; do not guess unimplemented layouts.

## Device-oriented design

The parser is allocation-free. It borrows the CNMT byte span, uses fixed-size
FFI input/output records, performs checked offset/count arithmetic and retains
no pointers. Patch parsing is an in-crate Rust call, not an FFI round trip
through C++. This avoids temporary vectors, duplicate parsing passes and
metadata copies on Android ARM64.

The Rust ABI self-check verifies the 32-byte input and 88-byte output layouts.
The existing host regression executable already links the Rust static library,
so the C++ compatibility tests exercise the Rust implementation through the
same API used by Android.

## Regression coverage

Rust tests cover all known fixed header types, SystemUpdate v1/v2, unsupported
versions, invalid variation flags, truncated tables, unknown opaque types,
partial output on errors and the stable C ABI. Existing C++ tests continue to
cover application, patch, add-on, delta, SystemUpdate, header mismatches,
unknown types and omitted SystemUpdate headers. Additional C++ regressions
cover invalid inputs, mismatched CNMT layout, the 4,096 variation limit and
invalid nested patch data.

## Scope and next migration

This is structural metadata parsing only. It does not interpret delta payloads,
patch installation actions, rights/tickets, NCA decryption, ExeFS/RomFS or
guest-process initialization. The next conversion should target an existing
portable content parser with a clear standalone contract, then continue toward
NCA section reading and cryptographic primitives. Device-wide testing remains
deferred until the application migration is complete.
