# Phase 2.16 — RustCrypto NCA AES-CTR and integrity path

## Change

The Android NCA section-integrity diagnostic no longer owns a second AES-CTR implementation in C++. Its narrow JNI adapter now delegates to the Rust core:

- AES-CTR key-area slot unwrap: `peanuts_nca_aes_ctr_key_unwrap`.
- Absolute-offset AES-CTR range decryption: `peanuts_nca_aes_ctr_decrypt_at_offset`.
- AES-CTR mode/counter management: RustCrypto `ctr::Ctr128BE<Aes128>` (ctr 0.10.1, aes 0.9.4).
- Streaming SHA-256: RustCrypto `sha2` 0.11.3.

The NCA header AES-XTS implementation remains in the current header-decryption layer. The C++ key-area AES-CTR unwrap and CTR section-decryption classes and their duplicate C++ test vectors were removed. Their key unwrap, arbitrary-offset read and OpenSSL known-answer tests now run in Rust.

## Crypto semantics retained

1. For rights-ID-free content, derive the AES-CTR key using Atmosphère SPL `GenerateAesKey`: decrypt the fixed `KeyGenerationSource` with the selected key-area access key, then decrypt the AES-CTR key-area slot with the derived key.
2. Form the 128-bit CTR initial value as big-endian upper IV followed by the big-endian absolute NCA-entry block index (`absolute_nca_offset / 16`).
3. For an unaligned range, seek the RustCrypto CTR stream by `absolute_nca_offset % 16` bytes.
4. Keep reads bounded to 1 MiB at the FFI boundary and validate offset/length bounds before touching the destination.
5. AES-CTR plaintext is not trusted until the authenticated NCA hierarchical integrity check succeeds. No integrity check is bypassed and no key material is emitted in diagnostics.

## Regression coverage

- Two-stage Atmosphère key-area AES-CTR key-unwrapping OpenSSL reference.
- AES-CTR absolute NCA offset OpenSSL EVP known-answer vector at offset `0xC00`.
- Partial unaligned random-access range from the same vector.
- Rust FFI success/error handling and output-key clearing on unwrap failure.
- SHA-256 empty, short and streaming-boundary known-answer vectors.
- Android diagnostic dependency rule: CNMT reports `BLOCKED_DEPENDENCY` when Phase 2.06 has not authenticated every filesystem section. It is no longer counted as a second independent failure for the same section-integrity error.

## Device validation still required

The device report that motivated this change had a successfully parsed NCA header, verified Sign1 and FsHeader hash, but the HierarchicalSha256 master hash did not match. This patch replaces the duplicate C++ AES-CTR/key-unwrapping implementation with the RustCrypto implementation and records the selected backend. It does not establish that the supplied key-area access key is correct for the selected NCA. A fresh device diagnostic must show a verified master hash and verified data blocks before the AES-CTR key can be considered authenticated or CNMT can proceed.

Commercial game title loading, title rights/ticket processing and game execution are not established by this diagnostic.
