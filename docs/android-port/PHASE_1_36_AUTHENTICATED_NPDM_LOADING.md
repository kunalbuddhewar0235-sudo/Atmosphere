# Phase 1.36 — Authenticated NPDM Metadata Handoff

## Objective

Close the trust gap left by Phase 1.35. A structurally valid META/NPDM must not configure process affinity or thread priorities until its ACID signature and the signed ACID authorization are verified.

## Changes

- Added an RSA-2048 / RSA-PSS / SHA-256 verifier for ACID signatures. The signed message is the byte range beginning at `ACID.modulus` and using the length declared by `ACID.size`, matching Atmosphère's loader convention.
- Added retail key-generation 0 and 1 ACID verification roots, copied byte-for-byte from Atmosphère's production key table. The production authentication path rejects development/non-production ACID metadata and unsupported key generations.
- Copies the bounded NPDM input into a stable snapshot so structural parsing, program-ID validation, and signature verification consume the same bytes. Validates the signed ACID data extent against the containing ACID section before passing it to the cryptographic verifier.
- Verifies that ACI0's program ID is inside the signed ACID `program_id_min..program_id_max` authorization interval. It also requires the complete ACID KernelFlags region to be inside the ACID signed-data extent. The process affinity parser enforces that ACI0 KernelFlags are contained by ACID KernelFlags and that the NPDM default core/main priority are in range.
- Replaced the executor's public raw `GuestNpdmThreadAffinity` setter with an opaque `AuthenticatedGuestNpdmMetadata` handoff. The executor's raw NPDM entry point now calls the retail authenticator itself before applying the process profile, and requires the ACI0 program ID to exactly match the selected launch target (not merely fall inside ACID's authorized range).
- Arbitrary trust-anchor injection is guarded by `PEANUTS_NPDM_TESTING` and is available only in the host-native test target. It is not declared or compiled into the Android production build.
- Added a deterministic signed synthetic NPDM fixture and tests for valid PSS verification, tampered signatures, tampered signed data, ACI0 program-ID escalation, key-generation mismatch, non-production metadata, invalid ACID extents, and malformed section bounds.
- Added Boost multiprecision include wiring for the Android native target; RSA work occurs during metadata loading, not in the guest execution hot path.

## Security behavior

The production path fails closed: missing/invalid metadata, unsupported key generation, invalid ACID signature, non-production ACID, unsigned ACID KernelFlags, unauthorized ACI0 program ID, malformed KernelFlags, or a process executor that is no longer accepting configuration cannot result in applying the NPDM thread profile. ACI0 and the outer META header are not themselves covered by the ACID signature; their values are structurally checked and constrained by the signed ACID authorization. Full NPDM/file authenticity still depends on the NCA/content integrity checks that are outside this phase.

A caller cannot construct an authenticated metadata object by filling the affinity struct. In Android production, only the retail-root authenticator can populate its authenticated state.

## Explicit limitations

This phase creates a verified ACID/NPDM trust boundary and process-policy handoff; it does **not** implement the complete Horizon loader. The current static ELF64/AArch64 loader remains a diagnostic ELF loader, not an NRO/NSO/NCA loader. There is still no complete NCA signature/code-hash verification, NSO decompression/relocation, dynamic linking, complete NPDM FAC/SAC/KAC permission handling, kernel process creation, or production Switch content launch path. The metadata handoff must not be mistaken for game compatibility.

No on-device Nothing Phone 3a performance or commercial-game compatibility result is claimed. CI validates the host cryptographic/parser regressions and Android ARM64 build only.
