# Phase 0.98 — bounded plaintext NCA main-header view

## Scope

Adds a parser for the fixed 0x400-byte NCA main header after a caller has already obtained plaintext header bytes. It decodes the magic version, distribution/content type, key-generation metadata, content size, program ID, content index, SDK version, rights ID, and four section-sector ranges.

The parser is not wired to the encrypted NCA bytes acquired in Phase 0.97. It does not decrypt AES-XTS, parse or store console key files, derive keys, verify RSA signatures, validate section hashes, interpret rights IDs/title keys, parse CNMT, extract ExeFS/RomFS, or launch a title.

## Validation and memory behavior

- Requires a non-null source and at least 0x400 available bytes.
- Requires the containing NCA entry to be at least 0xC00 bytes.
- Accepts only NCA0 through NCA3 magic, distribution types 0–1, and content types 0–5.
- Rejects a declared content size larger than the containing PFS0 entry.
- Rejects a section range whose start sector exceeds its end sector.
- Parses into a fixed-size local value and publishes it only on success; the caller's prior output remains unchanged on every failure.
- Performs no heap allocation and reads no key material.

## Evidence boundary

Decoded field offsets and structure sizes are aligned with this repository's NcaHeader definition in libraries/libstratosphere/include/stratosphere/fssystem/fssystem_nca_header.hpp (sizeof(NcaHeader) == 0x400). The field view deliberately excludes raw signatures and the encrypted key area from the public result. Signature verification remains a separate cryptographic gate.
