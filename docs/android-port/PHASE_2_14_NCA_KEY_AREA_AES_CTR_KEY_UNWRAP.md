# Phase 2.14 — bounded NCA AES-CTR key-area unwrap

## Source-verified behavior

This phase follows the Nintendo NCA header and Atmosphère NcaReader/SPL derivation contract:

- The NCA effective key generation is the maximum of the two header generation fields (`key_generation` and `key_generation_2`).
- The NCA key-area index is limited to application (0), ocean (1), and system (2).
- **The `prod.keys` key-area suffix is the master-key revision, not the raw NCA effective generation.** The mapping is `master_key_revision = max(effective_generation - 1, 0)`. NCA generations 0 and 1 both select revision `00`; NCA generation 8 selects revision `07`.
- Accordingly, the selected user-supplied entry is `key_area_key_application_XX`, `key_area_key_ocean_XX`, or `key_area_key_system_XX`, where `XX` is the two-digit master-key revision.
- This mapping matches Atmosphère's SPL `GenerateAesKek` implementation: its secure-monitor path converts the supplied generation with `max(generation - 1, KeyGeneration_1_0_0)` before preparing the master key. Atmosphère's NcaReader passes the NCA header's proper/effective generation into that path.
- Atmosphère selects the AES-CTR key-area entry at encrypted-key-area offset `2 * 16` and derives the AES-CTR content key using the selected key-area access-key type. This implementation decrypts that 16-byte encrypted slot with the user-provided master-revision key-area access key.

The Rust parser receives the NCA effective generation and performs the revision conversion centrally. The JNI inspector and Rust filesystem loader therefore share exactly the same mapping. The parser only reads the selected key line; it rejects unsupported key indices/generations, missing or duplicate entries, and malformed hex. Output buffers are cleared on entry and on every failure. Unrelated prod.keys entries are ignored.

## Runtime behavior

- After the 0xC00-byte NCA header region passes AES-XTS decryption and structural validation, the inspector checks the NCA rights ID.
- A non-zero rights ID requires title-key/ticket resolution; it is not treated as a zero-rights key-area path.
- An all-zero rights ID selects the access-key line for the mapped master-key revision. The encrypted AES-CTR slot is unwrapped only if that key is present and valid.
- The diagnostic reports the NCA effective generation and the resolved `keyAreaKeySlot` revision separately. For example, effective generation 8 reports slot/revision 7.
- A completed AES block unwrap is not independently authenticated. The derived content key is trusted only after decrypted section data passes the NCA's hierarchical integrity checks. A hash mismatch remains a hard failure.
- The selected header key, prod.keys text copy, key-area access key, and derived content key are wiped from working buffers after use. No key bytes or key fingerprints are logged or persisted.

## Regression coverage

Host tests cover application/ocean/system selection, case-insensitive key-name parsing, duplicate and malformed entries, missing keys, unsupported index/generation, and output clearing. They explicitly verify generation 0 and 1 -> revision 0, generation 2 -> revision 1, generation 8 -> revision 7, and rejection of unsupported generation 32. A competing `_08` line is included in the generation-8 fixture to prove that the parser selects `_07`. AES block unwrap remains covered by the FIPS-197 AES-128 known-answer vector using the exact NCA key-area offset (32 bytes).

## Explicit limits

This phase resolves the key-area revision mapping and performs bounded NCA AES-CTR section reads. It does not claim full support for non-zero rights IDs without an authenticated ticket/title key, AES-XTS sections, AES-CTR-Ex, skip-layer-hash, sparse/patch/compressed storage transforms, Sign2, ExeFS/RomFS extraction, or title launch. Unsupported paths continue to fail closed. Device-level validation must be repeated using the selected NCA package and user-supplied prod.keys; no commercial-game compatibility claim is implied.
