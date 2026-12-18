# Phase 2.18 — CNMT extended-header and extended-data validation

## Source-defined type layouts

The packaged CNMT header is 0x20 bytes. The validator independently checks the content-meta type, extended-header size, content-record counts, content-meta-record counts, computed extended-data start, and the remaining extended-data length before it interprets a known type.

The fixed extended-header sizes and fields follow the Atmosphère NCM definitions:

| Content-meta type | Value | Extended-header size | Validated fields |
|---|---:|---:|---|
| SystemUpdate | 0x03 | 0 or 0x04 | Optional declared extended-data size |
| Application | 0x80 | 0x10 | Patch ID, required system version, required application version |
| Patch | 0x81 | 0x18 | Application ID, required system version, declared extended-data size |
| AddOnContent | 0x82 | 0x18 | Application ID, required application version, content accessibilities, data patch ID |
| Delta | 0x83 | 0x10 | Application ID, declared extended-data size |

Other types, including DataPatch (0x84), remain structurally parsed but opaque. This phase does not invent a layout for them.

## Extended-data length and SystemUpdate tables

- Application and AddOnContent must not have extra extended-data bytes.
- Patch and Delta declared extended-data sizes must exactly equal the byte range between the content/meta records and the trailing SHA-256 digest. Patch nested table extents and aggregate counts are now validated; Delta nested data remains opaque.
- SystemUpdate may omit its fixed extended header; in that case it must not have extended data.
- With its 4-byte fixed extended header, the declared data size must match exactly.
- SystemUpdate extended-data versions 1 and 2 are bounded:
  - The data header is 8 bytes: version and firmware-variation count.
  - The ID table contains 4 bytes per variation.
  - The variation-info table contains 0x20 bytes per variation.
  - Version 1 must end after those two arrays.
  - Version 2 may append 0x10-byte ContentMetaInfo records for non-base variations. A variation's refer-to-base flag must be 0 or 1, and count/extent calculations are checked before acceptance.
- Variation counts and total appended meta records are capped at 4096 in this reader. Unknown SystemUpdate data versions are rejected.

All offset/size multiplications and additions are overflow-checked. A recognized but malformed layout is rejected. A type this phase does not recognize remains marked opaque instead of being falsely reported as validated.

## Integration boundary

The Meta-NCA path now performs these checks only after:
1. NCA production Sign1 verification.
2. NCA FsHeader SHA-256 checks.
3. Successful NCA section hierarchical SHA-256 verification.
4. PFS0 extraction of exactly one `.cnmt` entry.
5. Structural CNMT parsing and verification of the trailing CNMT SHA-256 digest.

If a recognized type has a malformed extended header or inconsistent declared data length, the Meta reader returns `cnmtExtendedMetadataInvalid` and does not publish the parsed summary or record vectors. JNI reports the error category and bounded metadata fields; the Android UI distinguishes validated fixed headers from opaque nested data.

## Regression coverage

Host-native tests cover Application, Patch, AddOnContent and Delta fixed headers; declared Patch/Delta data sizes; SystemUpdate version 1 and 2 table extents; invalid variation flags, unsupported versions, truncated arrays and mismatched fixed sizes; SystemUpdate without an extended header; unknown DataPatch remaining opaque; and Meta-NCA output rejection for an invalid recognized extended header even when its trailing digest is valid.

## Remaining limitations

Patch nested record identities, history digests, content references and install semantics are not interpreted. Delta nested data, content installation, type-specific DataPatch, ticket/title-key rights, AES-CTR-Ex, sparse/patch/compression storage, ExeFS/RomFS extraction, guest-process startup, full Horizon services, complete shader translation and game launch remain unfinished. The next safe increment is to validate Patch/Delta nested record arrays from the exact Atmosphère structures, with their aggregate count fields reconciled. No physical device test has been run for this phase; comprehensive device testing remains deferred until the whole application is complete.
