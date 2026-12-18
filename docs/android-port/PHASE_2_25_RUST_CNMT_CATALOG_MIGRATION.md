# Phase 2.25 — migrate CNMT package catalog verification into Rust

## Goal

Continue converting the existing content pipeline to Rust before adding new
runtime features. This phase moves the current CNMT-to-package catalog
reconciliation algorithm out of C++ and into the Rust core.

## Migrated behavior

- Canonical 16-byte content ID to lowercase 32-hex-digit NCA filename encoding.
- NSP/PFS0 and XCI secure-HFS0 NCA catalog matching.
- Duplicate CNMT content-ID detection.
- Duplicate package-entry detection.
- Zero-sized / invalid u40 content record-size rejection.
- Missing content entry and declared-size mismatch detection.
- Existing error precedence, failing-record index, and partial matched-record
  count semantics.

## Rust implementation and device-oriented design

The Rust module seeds a hash map from the fixed 16-byte IDs in CNMT, then scans
the package catalog and records only matching NCA entries. It does not allocate
temporary filename strings and does not build a duplicate index of every NCA.
The primary lookup therefore remains bounded to at most 4,096 content IDs even
when the PFS0/HFS0 catalog contains up to 65,536 entries. Capacity is reserved
up front with fallible reservation.

C++ remains a thin adapter: it presents borrowed package-name descriptors and
copies the bounded CNMT record values into the stable C ABI layout. Rust
retains no Android file descriptor, package name pointer, or record pointer.
No NCA payload bytes are loaded or hashed by this phase.

## Regression coverage

The Rust tests cover canonical filename generation, valid catalog matches,
missing and mismatched entries, duplicate package names, duplicate CNMT IDs,
partial match reporting, ignored zero-sized entries, rejection of noncanonical
uppercase names, the maximum u40 content size, out-of-range record sizes, and
empty catalogs.

The existing C++ catalog regression suite remains in place and now links the
Rust static library through the compatibility adapter. The unified workflow
must pass Rust unit tests, the C++ catalog tests, the full native regression
suite, Android unit tests, lint, and ARM64 APK build.

## Scope and next migration

The separate streaming CNMT content-hash verifier, CNMT digest verifier,
extended-header / patch-data parsers, NCA readers and cryptography, and package
container readers remain in C++ at this point. They are existing code to
migrate in subsequent Rust-first slices before expanding app functionality.
Device-wide testing remains deferred until the app's existing implementation
has been migrated and the complete runtime is ready.
