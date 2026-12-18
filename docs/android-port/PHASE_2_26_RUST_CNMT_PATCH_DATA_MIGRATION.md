# Phase 2.26 — migrate CNMT Patch extended-data validation into Rust

## Goal

Continue replacing existing portable C++ parser implementations with Rust
before adding new runtime features. This phase moves the standalone structural
validator for `PatchMetaExtendedData` into the Rust graphics/runtime core.

## Migrated behavior

- Validate the 0x1C-byte patch-data header and the existing 16 MiB input bound.
- Parse the six little-endian aggregate count fields.
- Compute the contiguous history-header, delta-history, delta-header,
  fragment-set, history-content, delta-content and fragment-indicator extents.
- Check each count multiplication and offset addition before slicing.
- Reconcile the sum of per-history content counts with the history aggregate.
- Reconcile per-delta fragment-set and content counts with the corresponding
  aggregate fields.
- Reconcile the fragment indicator count and require exact input-span
  consumption, rejecting both truncation and unexpected trailing bytes.
- Preserve the existing error categories and seven-field summary.

## Rust and Android design

The `cnmt_patch` Rust module is allocation-free. It uses bounded slices,
checked `usize` arithmetic and scalar counters; no table is materialized and no
payload is copied. The stable C ABI reports a fixed 28-byte summary. The current
C++ `CnmtPatchExtendedDataReader` remains as a thin compatibility adapter so
the existing CNMT extended-header dispatcher and NCA Meta reader need no
simultaneous rewrite.

The Rust core ABI self-check now verifies the patch summary layout. The unified
workflow links the Rust static library into the existing C++ patch-data
regression executable. Android CMake already links the Rust static library into
the ARM64 native library.

## Regression coverage

Rust unit tests cover empty and populated table graphs, all seven returned
counts, aggregate mismatches, truncated table bodies, fragment-indicator
length mismatches, oversized inputs, large table counts and the C ABI's
success / output-clearing failure behavior. The existing C++ test suite
continues to exercise the public compatibility adapter and historical
fixtures.

## Scope and next migration

This is structural validation only. Patch-history keys, content identities,
delta fragments, content installation semantics and decryption are not
interpreted. The next dependent existing parser to migrate is the CNMT
extended-header dispatcher, which consumes this validator for Patch metadata.
NCA readers, ticket/rights processing, container readers, Horizon services and
graphics translation remain in subsequent Rust-first migration slices.
Device-wide testing remains deferred until the existing application code has
been migrated and the complete app is ready.
