# Phase 2.05 — bounded plaintext CNMT structure reader

## Scope

Add a bounded structural parser for a caller-supplied plaintext CNMT body. The
reader targets the firmware 23.5.0-era 15.0+ record layout: a 0x20-byte
PackagedContentMetaHeader, 0x38-byte PackagedContentInfo entries (including
the five-byte little-endian content size), 0x10-byte ContentMetaInfo entries,
and a 0x20-byte trailing digest field.

The layout is cross-checked against the Switchbrew CNMT reference:
https://switchbrew.org/wiki/CNMT

## Safety properties

- Maximum input size: 16 MiB.
- Maximum content records and metadata records: 4096 each.
- Checked arithmetic for extended-header, content-record and metadata-record
  offsets.
- The record region must end before the trailing 32-byte digest field.
- Outputs are committed only after the entire structure is bounds-checked and
  decoded; invalid input clears partial output.
- Type-specific extended data remains opaque and is reported only by byte size.

## Explicit limitations

This is not an NCA reader or decryptor. It accepts plaintext CNMT bytes only.
It does not derive or store keys, decrypt NCA XTS/CTR sections, verify the
trailing SHA-256 digest, validate ticket rights, interpret type-specific
extended data, extract ExeFS/NSO, or create a guest process. A digest is marked
present but unverified. The parser is a read-only metadata foundation, not a
title-launch milestone.

## Tests

The native test covers the five-byte size decode, both record arrays, opaque
extended data accounting, truncation, excessive record counts, input limits,
and record offsets crossing the digest boundary.
