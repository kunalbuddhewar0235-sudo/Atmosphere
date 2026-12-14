# Phase 0.98 — decrypted NCA main-header structural validation

## Evidence basis

Atmosphere's `NcaHeader` structure is 0x400 bytes. Its main fields begin at offset 0x200: NCA magic, distribution/content types, key-generation and key-index metadata, content size, program ID, content index and SDK add-on version. Atmosphere's NCA reader accepts the current `NCA3` magic and rejects deprecated `NCA0`–`NCA2` values. The declared distribution and content-type enum ranges are also defined by the source structures.

## Implementation

- Added a bounded parser for an already-decrypted 0x400-byte main header.
- Checks buffer validity/size, exact NCA3 magic, known distribution/content enum values, and a non-zero declared content size no larger than the enclosing NCA entry.
- Returns only the selected non-secret metadata fields.
- Compiled the validator into the Android native library and added a host regression executable to the unified CI.

## Explicit boundary

This phase does not decrypt the encrypted 0xC00 header region, obtain or parse key material, derive generation keys, verify RSA signatures, authenticate section hashes, parse section headers, decrypt NCA sections, parse CNMT, or launch content. The API must receive plaintext from a separately verified decryption layer; it must never be called on ciphertext merely because a 0xC00 read succeeded.

## Tests

Covers a valid header and metadata extraction, null buffer, short header, deprecated/invalid magic, out-of-range distribution/content values, zero content size, and a size exceeding the enclosing NCA file.

## Device and memory impact

The parser uses fixed-offset scalar reads and no allocations. It does not expand guest memory, change native frame cadence, or modify Android refresh-rate behavior. This phase is host-regression verified; it does not claim device decryption support.
