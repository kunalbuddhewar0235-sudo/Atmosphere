# Phase 2.09 — NCA section-header SHA-256 verification

## Finding

The decrypted 0xC00-byte NCA header region contains four filesystem-header
slots and four 32-byte SHA-256 digests stored in the main header. Atmosphère's
`NcaFsHeaderReader` computes SHA-256 over each present 0x200-byte filesystem
header and compares it with the corresponding `fs_header_hash`. The app
previously decrypted the region and parsed FsInfo ranges but did not perform
this separate filesystem-header hash comparison.

## Change

After XTS decryption and main-header structural validation, the app now
computes SHA-256 over each present section-header slot and checks it against
the matching digest in the decrypted main header. Absent FsInfo slots are
skipped. A mismatch rejects the whole decrypt operation before plaintext or
metadata is committed, and the report identifies the failing slot.

The SHA-256 implementation is the existing Atmosphère/libvapours generator;
the host-native regression compiles the same generic implementation used by
the Android library.

## Regression coverage

- The existing encrypted NCA3 fixture passes; it has no active FsInfo sections,
  so the production decryptor correctly reports zero section-header digests
  checked for that sample.
- A deterministic verifier test activates section slot 0 in a synthetic
  decrypted region, checks a fixed known SHA-256 digest for the 0x200-byte
  header, then changes one byte and requires `SectionHeaderHashMismatch`.
- Empty FsInfo slots are skipped; null and truncated region inputs are rejected.
- The decryptor still commits plaintext and metadata only after all present
  hashes pass. Existing wrong-key, short-input and structural parser tests
  remain active.

## Verification boundary

This confirms that each decrypted FsHeader matches its stored SHA-256 digest.
It does not authenticate those digest fields by itself: the NCA Sign1 status
is reported separately. It also does not verify hierarchical section-data
hash trees, Sign2, CNMT, rights, ExeFS/RomFS, or game launch compatibility.
