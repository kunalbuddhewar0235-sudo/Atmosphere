# Phase 2.05 — NCA plaintext main-header metadata parser

## Evidence basis
The parser mirrors the fixed `NcaHeader` layout in `libraries/libstratosphere/include/stratosphere/fssystem/fssystem_nca_header.hpp` and the format gate in `fssystem_nca_reader.cpp`. The authoritative structure is 0x400 bytes, with two 0x100-byte signatures before the NCA magic; the current accepted magic is NCA3. Atmosphere treats NCA0–NCA2 as unsupported SDK versions.

## Change
A bounded, allocation-free parser now reads the NCA3 main-header fields from an already-plaintext 0x400-byte buffer. It extracts distribution/content type, key-generation fields, key index, content size, program ID, content index, SDK add-on version, header-signature key-generation, rights ID and four filesystem-info records. Key generation is the maximum of the two header generation fields, matching `NcaHeader::GetProperKeyGeneration()`.

## Critical limits
- This parser does not decrypt the encrypted NCA header.
- It does not verify either header signature or any integrity hash.
- It does not derive title keys or key-area keys.
- It does not interpret section-header encryption/hash modes or parse CNMT.
- It must not be used to mark an NCA trusted or launchable.

The device-acquired bytes from Phase 0.97 are encrypted, so the parser intentionally cannot be applied to them until the verified header XTS decryption path and key configuration are integrated.
