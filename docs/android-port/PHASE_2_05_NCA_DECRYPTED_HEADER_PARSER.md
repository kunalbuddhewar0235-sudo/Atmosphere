# Phase 2.05 — bounds-checked decrypted NCA main-header parser

The bundled Atmosphère NCA header layout defines a 0x400-byte main header, NCA0–NCA3 magic at offset 0x200, type and key-generation bytes, content size and program ID, a 16-byte rights ID, and four filesystem-info records.

This phase adds a parser for an **already-decrypted** 0x400-byte main header. It decodes those fields and validates pointer/length/entry bounds, NCA magic, supported distribution/content type values, minimum content size and content size not exceeding the enclosing PFS0 entry. Results are published transactionally.

Regression tests cover NCA0–NCA3, field offsets and endian decoding, key-generation selection, malformed values and failure preservation.

This is not a cryptographic implementation: it does not decrypt Phase 0.97 ciphertext, parse keys, derive key generations, verify signatures or integrity, decrypt filesystem headers, parse CNMT, extract ExeFS/RomFS or launch titles. Raw ciphertext is not accepted as valid parser input.
