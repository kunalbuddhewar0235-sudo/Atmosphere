# NCA hierarchical SHA-256 section integrity

## Implementation

The bounded verifier accepts an already-authenticated 0x200-byte FsHeader,
the corresponding NCA main-header FsInfo section range, the NCA-entry size,
and an exact random-access read callback. It validates the section and both
FsHeader regions before reading content. Memory use is bounded by the hash
layer and one data block; it does not materialize the complete section.

For HierarchicalSha256Hash (HashType 2), the verifier:

1. Reads the hash-layer region declared in the FsHeader and hashes those
   bytes with SHA-256.
2. Compares that digest to the FsHeader's 32-byte fs_data_master_hash.
3. Reads each data block using the FsHeader-declared power-of-two block size.
4. Verifies each data block against its 32-byte digest in the hash layer.
5. Reports verified block count and the exact failing block, without publishing
   a verified data view after any mismatch.

The FsInfo record is the 16-byte main-header structure
`start_sector`, `end_sector`, `hash_sectors`, `reserved`. These are raw
main-header fields and are preserved as-is. They do not replace the two
region descriptors in the FsHeader: the FsHeader supplies the relative
hash-region offset/size and data-region offset/size used by this verifier.

## Encryption and source layering

Supported inputs include unencrypted sections and AES-CTR sections when the
read callback returns plaintext for the requested absolute NCA-entry offset.
The AES-CTR read path constructs the counter as big-endian
`upper_iv` followed by big-endian `absolute_nca_offset / 16`, with the
intra-block byte offset preserved for unaligned reads. This follows the
vendored Atmosphère implementation in
`fssystem_nca_file_system_driver.cpp` and
`fssystem_aes_ctr_storage.cpp`: the NCA filesystem body is selected at its
NCA-entry-relative offset, AES-CTR storage is layered over that body, and the
hierarchical SHA-256 storage reads the resulting plaintext.

For rights-free NCA content, the software AES-CTR key is unwrapped from the
key-area slot selected by the NCA's key index and proper key generation.
Rights-ID content requires an explicit matching user-supplied title key or
the authenticated-ticket path. Key bytes are never included in diagnostics,
reports, or test output.

## Deliberate support boundary

The verifier rejects AES-CTR-EX, unsupported SHA3 variants,
HierarchicalIntegrityHash, skip-layer-hash, transformed sparse/patch/
compressed layouts, malformed offsets, overlapping regions, excessive block
sizes, and truncated hash layers. These transformations require their own
source-backed storage pipeline before they can be safely verified.

The caller must supply the FsHeader only after its stored section-header
SHA-256 has been verified. A successful section integrity result is one
independent validation step; it does not by itself authenticate Sign1/Sign2,
verify the CNMT trailing digest or package content catalog, extract
ExeFS/RomFS, or establish title-launch compatibility.

## Failure diagnostics

The integrity result preserves the original ABI prefix and appends diagnostic
fields for the absolute section offset, absolute hash/data region offsets and
sizes, the expected FsHeader master digest, and the calculated digest of the
decrypted hash region. These values are populated on a master-hash mismatch
and later data-block failures whenever the layout and hash-region read are
available.

For AES-CTR reads, the Android diagnostic reports only the FsHeader upper IV,
selected key generation/index, first successful absolute NCA-entry counter
offset, counter block index, read count, and decrypted byte count. It never
logs the unwrapped AES key, key-area access key, title key, or prod.keys text.

## Regression coverage

Rust fixtures cover bounded multi-block data with a partial final block,
one-sector section geometry, preserved FsInfo field values, master/data hash
mismatches with retained diagnostics, section-relative reads, and AES-CTR
random-access behavior. The CTR regression includes an OpenSSL EVP
AES-128-CTR known-answer vector at absolute NCA offset 0xC00 and checks
unaligned reads against an independent test-only implementation of
Atmosphère's big-endian counter construction. The Android C++ decryptor has
the same absolute-offset known-answer vector. The vector uses test-only key
material and does not include any user key or real package secret.

The on-device `masterHashMismatch` remains a separate unresolved input
diagnostic until the new expected/calculated digest, region geometry, and
CTR offset telemetry is collected against the same package. No integrity
check has been relaxed or bypassed.
