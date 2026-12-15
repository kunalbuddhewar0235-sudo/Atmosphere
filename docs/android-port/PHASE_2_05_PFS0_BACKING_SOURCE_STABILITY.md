# Phase 2.05 — PFS0 backing-source version stability

## Finding

Phase 2.04 bound parsed metadata to the exact source object and rejected truncation/extension. A seekable file could still be modified in place without changing its length; size and object identity alone would not detect that same-size rewrite.

## Correction

- ReadOnlyByteSource now exposes an optional `isStable()` contract. Immutable test and memory sources retain the default stable behavior.
- FileDescriptorByteSource snapshots device, inode, size, modification timestamp and change timestamp when it duplicates the descriptor.
- `isStable()` rechecks that snapshot with `fstat`; non-empty reads check both before and after `pread`.
- PFS0 parsing checks source stability before reading, after metadata reads and immediately before committing parsed metadata.
- Entry reads, chunk streaming, zero-copy entry views and the bounded NCA header-region read reject unstable backing sources.

## Regression coverage

The file-source test edits one byte while preserving file length and advances timestamps explicitly; the original source must become unstable and reject reads. The fd/PFS0 integration test parses and reads a fixture, performs a same-size payload rewrite through a second descriptor, then verifies that PFS0 reports `SourceChanged` and leaves the caller's output unchanged. Existing truncation, descriptor duplication, streaming and transactional parse tests remain.

## Device and performance impact

The source-version check uses bounded `fstat` metadata and does not hash or copy the package. It adds a metadata check around each descriptor read; chunk reads remain bounded to the existing 256 KiB default / 1 MiB maximum. No NCA data is materialized wholesale.

## Limitations

The check detects ordinary in-place mutations reported through POSIX file identity and timestamps. It is not a cryptographic content hash and cannot defend against a hostile filesystem/provider that deliberately restores or forges metadata. Callers must still treat selected package sources as immutable during use.

## Scope

This does not decrypt NCA, authenticate signatures, parse decrypted CNMT, resolve title rights, extract ExeFS/RomFS, create Horizon processes from title content, or launch games.
