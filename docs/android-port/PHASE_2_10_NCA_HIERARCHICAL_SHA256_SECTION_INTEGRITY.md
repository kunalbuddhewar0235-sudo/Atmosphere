# Phase 2.10 — bounded NCA hierarchical SHA-256 section integrity

## Implementation

Add a streaming, bounded verifier for the NCA HierarchicalSha256Hash
filesystem format using the repository's vendored Atmosphère definitions and
implementation as the source of truth.

The verifier accepts an already-authenticated 0x200-byte FsHeader, the
corresponding main-header FsInfo range, the NCA entry size, and an exact
random-access read callback. It validates the section and both relative
regions before reading any content. Memory use is bounded by the hash layer
and one data block; it does not allocate or copy the complete section.

For the supported format, the verifier:

1. Reads the hash-layer region and verifies its SHA-256 against
   fs_data_master_hash in the FsHeader.
2. Reads each data block using the declared power-of-two hash block size.
3. Verifies each data block against its 32-byte digest in the hash layer.
4. Reports the number of complete blocks verified and the exact failing block
   index without publishing a successful result after a mismatch.

## Deliberate support boundary

This initial verifier only accepts HashType::HierarchicalSha256Hash (2) and
EncryptionType::None (1). It rejects AES-XTS, AES-CTR, AES-CTR-EX, SHA3
variants, HierarchicalIntegrityHash, sparse/patch/compressed transformations,
malformed offsets, overlapping regions, excessive block sizes, and truncated
hash layers. These formats need their own source-backed storage/decryption
pipeline before they can be safely verified.

The caller must supply the FsHeader only after its stored FsHeader SHA-256 has
been verified and must report this verifier as one independent check. This
does not authenticate Sign1/Sign2, decrypt title content, verify CNMT/rights,
extract ExeFS/RomFS, or establish title-launch compatibility.

## Regression coverage

The native test uses deterministic SHA-256 fixtures and covers valid
multi-block data including a partial final block, corrupted data, corrupted
master hash layer, unsupported hash/encryption types, invalid block size and
layer count, overlapping/out-of-range regions, invalid FsInfo ranges, and
source read failures.
