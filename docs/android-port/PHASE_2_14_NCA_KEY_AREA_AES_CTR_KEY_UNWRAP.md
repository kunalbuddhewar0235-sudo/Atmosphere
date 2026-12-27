# Phase 2.14 — bounded NCA AES-CTR key-area unwrap

## Source-verified behavior

This phase follows the existing Atmosphère NCA reader contract:

- The NCA effective key generation is the maximum of the two header generation fields.
- The NCA key-area index is limited to application (0), ocean (1), and system (2); key-area type selection is generation-major with three types per generation.
- The corresponding user-supplied prod.keys entry is selected as `key_area_key_application_XX`, `key_area_key_ocean_XX`, or `key_area_key_system_XX`, where `XX` is the two-digit effective generation.
- Atmosphère's NcaReader selects the AES-CTR entry at encrypted-key-area offset `2 * 16` and calls `GenerateAesKey` with that 16-byte source and the selected key-area access key. Atmosphère SPL's `GenerateAesKey` first loads the access key using the fixed `KeyGenerationSource` (`89615ee05c31b6805fe58f3da24f7aa8`), then decrypts the selected NCA key-area block. The implementation therefore performs two AES-128-ECB decryptions: `derived_aes_key = AES-DEC(key_area_access_key, KeyGenerationSource)`, followed by `nca_aes_ctr_key = AES-DEC(derived_aes_key, encrypted_key_area[2])`.

The parser only reads the matching key line. It rejects unsupported key indices and generations, missing/duplicate entries and malformed hex. Output buffers are cleared on entry and failure. It ignores unrelated prod.keys entries.

## Runtime behavior

- After the 0xC00-byte NCA header region passes AES-XTS decryption and structural validation, the inspector checks the NCA rights ID.
- A non-zero rights ID is reported as `rightsIdRequiresTitleKey`; this code does not attempt title-key or ticket processing.
- An all-zero rights ID selects the appropriate key-area access-key line. The encrypted AES-CTR slot is unwrapped only if that key is present and valid.
- The JSON result exposes `ncaAesCtrKeyStatus` and `ncaAesCtrKeyUnwrapCompleted`. A completed AES block unwrap is not independently authenticated until the resulting key can be used to decrypt data and that data passes its integrity checks. It explicitly reports `ncaAesCtrSectionDecryptionPerformed=false`.
- The selected header key is wiped immediately after header decrypt. The complete in-memory prod.keys copy and both key-area/derived-key buffers are wiped after key selection/unwrap. No key is persisted or logged.

## Regression coverage

Host-native tests cover application/ocean/system key naming, case-insensitive key-name parsing, duplicate and malformed entries, missing key, unsupported index/generation, and size limits. The AES block unwrap is checked against the FIPS-197 AES-128 known-answer vector using the exact NCA AES-CTR slot offset (32 bytes). Failure cases verify destination clearing.

## Explicit limits

This is key readiness, not section decryption. The NCA AES-CTR key is not yet used to read/decrypt section content. AES-CTR IV construction and random-access offset handling, streaming decrypt reads, plaintext hash-layer ordering, skip-layer-hash, AES-XTS sections, AES-CTR-Ex, sparse/patch storage, compression, title-key/rights processing, CNMT/Meta NCA, ExeFS/RomFS and title launching remain outside this phase. Unsupported paths continue to fail closed. No device-level test or commercial game compatibility claim is made here.
