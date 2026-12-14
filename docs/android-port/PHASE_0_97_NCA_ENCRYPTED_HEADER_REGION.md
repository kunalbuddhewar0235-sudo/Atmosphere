# Phase 0.97 — bounded encrypted NCA header-region acquisition

## Format evidence

Nintendo Switch Brew documents the first 0xC00 bytes of an NCA as an encrypted region containing a 0x400-byte main header and four 0x200-byte section-header slots. The NCA magic is located at offset 0x200 in the decrypted header; therefore a raw ciphertext prefix is not expected to expose it.

## Implementation

- Added NcaHeaderRegionReader with a fixed 0xC00-byte read ceiling.
- Rejects a null destination, insufficient output capacity, and NCA entries shorter than 0xC00 bytes.
- Reads into a fixed 3 KiB stack candidate and publishes bytes to the caller only after the full read succeeds and the source size remains unchanged.
- Uses Pfs0EntryByteSource to constrain reads to the selected, already-validated PFS0 entry.
- Android UI now reports the full encrypted header-region read and whether raw NCA magic happens to be visible. Visibility is diagnostic only and is not an authenticity or validity decision.

## Regression coverage

The native test covers exact region size, deterministic byte transfer, invalid destination, insufficient destination capacity, short NCA entry, read failure, source-size mutation during read, and transactional output preservation.

## Explicit non-goals

This phase does not implement AES-XTS header decryption, key-file parsing, key generation selection, RSA signature verification, integrity verification, CNMT parsing, rights-ID/title-key processing, ExeFS/RomFS extraction, guest process creation, or title launch. No user key material is read or persisted by this change.

## Device and memory behavior

The reader has a fixed 3 KiB stack scratch buffer plus a fixed 3 KiB caller buffer. It does not allocate according to NCA entry size or load the multi-gigabyte NCA into RAM. It does not change guest memory limits, CPU affinity, render cadence, display refresh rate, or native frame-rate behavior.
