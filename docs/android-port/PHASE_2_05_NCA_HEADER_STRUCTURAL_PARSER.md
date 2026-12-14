# Phase 2.05 — decrypted NCA main-header structural parser

## Evidence and format boundary

The repository's Atmosphère NcaHeader definition fixes the main header at 0x400 bytes, with the NCA3 magic at offset 0x200, rights ID at 0x230, and four 0x10-byte FsInfo records beginning at 0x240. Sector offsets use 0x200-byte sectors. The existing NcaReader performs AES-XTS header decryption before checking magic and signature; raw ciphertext from Phase 0.97 is not suitable input to this parser.

## Implementation

Adds a host-testable parser that accepts an already-decrypted 0x400-byte main header and the containing NCA entry size. It checks NCA3 magic, distribution/content enums, key index, header-signature generation, NCA content-size bounds, and up to four non-overlapping, in-bounds section ranges. It extracts scalar metadata and the rights ID presence flag without resolving keys.

Output is transactional: failed parsing leaves the caller's prior metadata untouched.

## Regression coverage

Tests cover valid two-section metadata, magic and enum failures, key-index and signature-generation limits, NCA size bounds, invalid/overlapping/out-of-bounds section ranges, null/short buffers, and transactional output preservation.

## Explicit non-goals

This phase does not decrypt AES-XTS, parse prod.keys or title.keys, derive keys, verify RSA signatures or NCA integrity, parse CNMT, resolve rights IDs, decrypt section contents, extract ExeFS/RomFS, or create a guest process. The parser must be called only after a separately implemented and tested decryption stage supplies plaintext. No cryptographic success is inferred from structural parsing.
