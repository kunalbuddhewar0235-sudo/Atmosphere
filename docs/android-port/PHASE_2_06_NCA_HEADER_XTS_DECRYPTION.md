# Phase 2.06 — bounded NCA header AES-XTS decryption

## Scope

This phase extends the existing NSP/PFS0 metadata and 0xC00-byte encrypted NCA header-region reader. It reads only the `header_key` entry from a user-selected `prod.keys` document, decrypts the first NCA header region, and validates the decrypted 0x400-byte main-header structure with the existing parser.

The key file is opened through Android's Storage Access Framework. The app stores only the selected document URI permission; it does not store key bytes. Native temporary copies of the selected file text, parsed header key, AES schedules, sector buffers and plaintext header buffer are cleared after use.

## Format behavior

- The encrypted region is exactly 0xC00 bytes: six 0x200-byte sectors.
- AES-XTS uses the two 16-byte halves of the 32-byte `header_key`.
- The tweak IV contains the sector number in big-endian form in its final eight bytes; the first eight bytes are zero.
- XTS GF multiplication uses the 0x87 reduction polynomial, matching the vendored Atmosphère XTS implementation.
- NCA3 uses successive sector numbers for the six header sectors.
- NCA2 uses sector numbers 0 and 1 for the main-header sectors, then sector number 0 for each of the four section-header sectors.
- The decrypted main header must contain an accepted NCA2 or NCA3 magic and pass the existing structural field/bounds parser before output or metadata is published.

## Tests

The host-native test uses a deterministic NCA3 0xC00-byte ciphertext fixture generated independently from the implementation, plus the corresponding 32-byte test-only header key. It checks parsed NCA version, program ID, content size/index/type, key generation, rights ID and section-header fields. Negative tests cover missing/duplicate/malformed `header_key`, oversized key files, wrong keys, short header regions, and undersized NCA entries. Output buffers and metadata must remain unchanged after decryption failures.

## Explicitly unsupported

This phase does **not** verify the NCA RSA header signature, section hashes/integrity, CNMT, rights-managed content, AES-CTR section data, sparse/patch layers, ExeFS/RomFS, or title launch. The result is a decrypted and structurally parsed main header only, not authenticated content and not a runnable title.

## Device validation

After CI builds the APK, select the NSP package and a compatible `prod.keys` document, then run **PHASE 2.06 · DECRYPT FIRST NCA HEADER**. The report should show NCA2/NCA3, content size, program ID, key-generation fields and rights ID, while continuing to state that signature/integrity verification and title launch were not performed. Do not share the key file or its contents in diagnostic reports.
