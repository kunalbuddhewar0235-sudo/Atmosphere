# Phase 2.12 — bounded CNMT content-record SHA-256 verification

## Source-backed format contract

A packaged CNMT content record contains a 32-byte expected digest followed by
the ContentInfo fields, including a 16-byte ContentId and a 40-bit little
endian content size. Atmosphère's NCM stores that digest in
PackagedContentInfo::digest, derives the installed filename from the raw
ContentId bytes as lowercase hexadecimal plus .nca, and compares a
streamed SHA-256 of the complete content bytes against the digest before
accepting the content.

The new CnmtContentHashVerifier implements that independent contract for
PFS0/NSP sources. It resolves the exact ContentId-derived NCA entry, rejects
a size mismatch before reading data, streams through the existing bounded
PFS0 chunk reader, checks source/archive identity and stability, and compares
the final SHA-256 digest in constant-time style.

## Memory and source-safety properties

- Does not materialize the NCA entry or package in memory.
- Uses the existing bounded PFS0 chunk buffer (default 256 KiB; maximum 1 MiB).
- Verifies the archive is bound to the exact same source object used for parse.
- Rejects a changed source before, during, or after chunk streaming.
- Reports the exact number of bytes hashed on partial failures.
- Requires the streamed byte count to equal the CNMT 40-bit declared size.

## Regression coverage

The native regression fixture builds a real minimal PFS0 container around a
deterministic NCA-like payload and exercises multiple chunk sizes, successful
digest verification, mismatched digest, declared-size mismatch, missing
ContentId, invalid record size, invalid chunk size, a different same-sized
source object, and a source invalidated during streaming.

## Explicit integration boundary

This commit adds a reusable verifier and CI coverage. It does not yet extract
plaintext CNMT from a Meta NCA or call this verifier from the Android package
inspection screen. NCA section decryption, CNMT discovery/parsing from real
Meta content, rights/ticket handling, type-specific extended data, executable
extraction, and title launch remain separate steps. The trailing digest
exposed by PackagedContentMetaReader::GetDigest() is not checked by this
per-content verifier and remains separately unverified.
