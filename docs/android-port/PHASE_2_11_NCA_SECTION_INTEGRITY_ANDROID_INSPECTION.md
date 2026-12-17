# Phase 2.11 — NCA section-integrity checks in Android package inspection

## Integration

Connect the Phase 2.10 bounded Hierarchical SHA-256 verifier to the existing
PFS0 NCA inspection path. The package inspector passes the selected NCA entry
as a bounded random-access source; offsets consumed by the verifier are
relative to that NCA entry, not to the containing NSP.

The decrypted 0xC00 header contains the 0x400-byte main header followed by
four 0x200-byte FsHeader slots. Each FsHeader is provided to the section
verifier only after the existing header decryptor has verified its stored
SHA-256 digest. For each present FsInfo entry, inspection reports the
filesystem type, hash type, encryption type, status, error, and number of
data blocks verified. A failing block index is included when applicable.

The random-access callback checks source stability both before and after each
read. If the backing NCA entry changes during verification, inspection fails
with a sourceChanged result rather than emitting a successful report.

## Report semantics

- `sectionIntegrityVerified` is true only when at least one section is present
  and every present section passed the currently supported verifier.
- `sectionIntegrityStatus` is `verified`, `partial`, `unsupported`,
  `failed`, or `noSections`.
- The result array contains a per-section `verified`, `unsupported`, or
  `failed` status and a stable error identifier.
- Top-level NCA header inspection success remains separate from the section
  integrity outcome. Sign1 status also remains a separate result.

## Support boundary

The Android inspector currently verifies only unencrypted
`HierarchicalSha256Hash` sections without metadata-hash, sparse, patch, or
compression transformations. AES-XTS/CTR section decryption,
`HierarchicalIntegrityHash`, SHA3 hash variants, Sign2, CNMT digest and
rights processing, ExeFS/RomFS extraction, executable loading, and title
launch remain separate work. An unsupported section is never counted as
verified.

## Device validation

After the integrated Android build passes, select an NSP and its authorized
`prod.keys` file in the app and run the existing “decrypt first NCA header”
inspection. Confirm the JSON/status includes the per-section result array,
verified/unsupported/failed counts, and an honest overall section-integrity
status. For common encrypted NCA sections, an `unsupported` result is expected
until the section decryption pipeline is implemented; it is not a device-test
failure by itself.
