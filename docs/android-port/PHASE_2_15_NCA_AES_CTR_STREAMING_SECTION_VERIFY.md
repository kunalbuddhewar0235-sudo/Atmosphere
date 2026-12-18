# Phase 2.15 — streaming NCA AES-CTR section reads and integrity verification

## Verified storage order

The implementation follows the Atmosphère NCA filesystem storage sequence:

1. The raw section storage is created from the NCA entry at `startSector * 0x200`.
2. For `EncryptionType::AesCtr`, the AES-CTR storage is applied to that raw section storage.
3. `CreateStorageByRawStorage` adds the hierarchical SHA-256 hash verification storage around the already-decrypted raw storage.
4. Compression, when present, is a later storage layer. This phase rejects it rather than treating compressed storage as supported.

The source code confirms that the hash layer therefore receives plaintext after AES-CTR decryption.

## CTR counter and arbitrary-range behavior

The section header stores `NcaAesCtrUpperIv` at FsHeader offset `0x140`. The value is read as the little-endian NCA structure field, then encoded into the first eight IV bytes in big-endian form. The second eight bytes are the big-endian NCA-entry-relative byte offset divided by the AES block size (16).

Atmosphère constructs the initial IV from the section's absolute NCA byte offset and adds the requested sub-read offset divided by 16. The new decryptor performs the equivalent operation directly for each requested range. It supports reads beginning or ending within an AES block, so the verifier may request a non-block-aligned hash region or final partial data block without loading or decrypting the surrounding section.

The JNI read adapter:
- Reads only the requested ciphertext range from the selected PFS0/XCI NCA entry.
- Decrypts that range in place using the verified key-area AES-CTR key and the FsHeader upper IV.
- Supplies plaintext to the existing hierarchical SHA-256 verifier.
- Rechecks source stability after the read and decryption.

No full NCA or section is materialized. Peak section-verification buffers are bounded to at most 1 MiB for the hash layer plus 1 MiB for one data block; the decryptor works in place and allocates no additional section-sized buffer.

## Strict eligibility

The AES-CTR path requires:
- A verified production NCA Sign1 header.
- A zero rights ID and a successfully unwrapped internal AES-CTR key-area key.
- FsHeader encryption type `AesCtr` (3).
- `HierarchicalSha256Hash` (2).
- No indirect, AES-CTR-Ex, sparse, patch metadata-hash, or compression transformation.

Rights-ID/title-key handling, `AesCtrEx`, `AesCtrSkipLayerHash`, AES-XTS sections, sparse/patch layers, compression, SHA3 and HierarchicalIntegrityHash remain unsupported and fail closed. A section marked AES-CTR but lacking a valid key or verified Sign1 is reported with a distinct unsupported reason.

## Result semantics

- `ncaAesCtrSectionDecryptionPerformed` becomes true only when the range callback actually decrypts bytes.
- The NCA AES-CTR key status remains `unwrappedUnverified` until at least one supported AES-CTR section passes its stored hierarchical hash checks.
- A passing encrypted section promotes the key status to `validatedBySectionHash`.
- A hash mismatch after decryption remains a failure and includes the block index; decryption being performed is not itself a pass.

The full in-memory `prod.keys` data and intermediate key buffers are wiped after the section loop and on early exits. No key material is logged or persisted.

## Regression coverage and limits

Host-native coverage includes an independently generated AES-128-CTR known-answer fixture, a random-access partial read that begins five bytes into a block and crosses a block boundary, plus wrong-key-size and out-of-range rejection. The integrity verifier test confirms AES-CTR mode is accepted only when its callback promises plaintext reads, while mismatched callback/header modes are rejected. Existing unencrypted SHA-256 tests continue to cover valid data, corrupt data, master-hash mismatch, malformed layouts and unsupported transforms.

This phase verifies only the supported AES-CTR plus hierarchical SHA-256 case. It does not provide title rights/ticket processing, AES-CTR-Ex, sparse/patch/indirect storage, compression, real Meta NCA CNMT extraction, ExeFS/RomFS loading, guest process launch, shader translation, or game compatibility evidence. Device testing remains deferred until the full app is complete.
