# Phase 2.08 — NCA main-header section-range validation

## Finding

The existing decrypted main-header parser extracted four FsInfo records but accepted malformed ranges, sections extending beyond the NCA entry/content size, and overlapping sections. It also exposed the Sign1 key-generation byte without validating its supported range.

## Change

- Require an NCA entry and declared NCA content size large enough to contain the 0xC00-byte encrypted header region.
- Validate each non-empty FsInfo interval as a nonzero, ordered, exclusive-end sector range.
- Check every section end against both the declared NCA content size and enclosing package-entry size.
- Reject intersecting section ranges.
- Reject header Sign1 key-generation values beyond the two production generations (0 and 1).
- Preserve all-or-nothing metadata publication and expose whether the rights ID field is nonzero.

## Validation

The native host test now covers all four NCA format magic versions, valid metadata extraction, invalid type/content-size fields, unsupported Sign1 generation, malformed and out-of-bounds ranges, overlapping ranges, adjacent non-overlapping ranges, transactional output preservation, and an empty rights ID.

## Limits

This remains structural parsing only. It does not verify Sign1 itself, verify Sign2, hash section filesystem headers, verify hierarchical section data, derive keys, process CNMT rights, decrypt section content, extract ExeFS/RomFS, or launch a title.
