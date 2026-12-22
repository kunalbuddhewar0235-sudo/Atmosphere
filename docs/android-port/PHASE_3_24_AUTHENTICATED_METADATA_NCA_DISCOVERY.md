# Phase 3.24 — Authenticated metadata-NCA discovery

## Objective

Connect outer-package discovery to the typed `VerifiedCnmt` boundary used by the process-owned Rust title runtime. This removes the old assumption that a caller has already selected a metadata NCA and supplied a CNMT filename.

## NSP / PFS0 path

- Scan only canonical lower-case, 32-hex-digit content-ID `.nca` names.
- Bound candidate processing to 4,096 entries.
- Decrypt and structurally parse each candidate header to read its content type. This byte is only a filter and is not treated as proof of authenticity.
- For a Meta candidate, require production NCA header Sign1 verification, the selected PartitionFS section's hierarchical SHA-256 integrity verification, and a unique `.cnmt` entry in the verified inner PFS0.
- Read the CNMT within the existing size limit, verify its trailing SHA-256 digest, and structurally parse it before returning the owned `VerifiedCnmt` type.
- `AuthenticatedTitleRuntime::load_from_pfs0_source` now feeds that typed result into the existing full outer-catalog reconciliation and Program NCA content-hash, Sign1, NPDM ACID, NCA Sign2, NSO/MOD0 and process-memory loading path.

## XCI discovery

The metadata discovery module also scans canonical NCA names in the XCI secure partition after the existing XCI reader validates the container structure, root HFS0 header digest, root-partition hashes and declared secure-entry hash prefixes.

This is **metadata discovery only** for XCI at this stage. The full authenticated title runtime still uses the PFS0 catalog/program loader; XCI-to-runtime HFS0 catalog integration remains a separate milestone. The current XCI reader does not claim retail CardHeader RSA signature verification.

## Security and failure behavior

- Missing or multiple CNMT files are rejected.
- Multiple authenticated Meta NCAs are rejected.
- Candidate count is bounded; content type alone never authorizes loading.
- Metadata NCA section data is consumed only inside the lifetime of the verified section view.
- Rights-ID protected metadata content requires an explicitly supplied `title.keys` mapping. This path does not infer keys from the device, derive platform secrets, or authenticate ticket provenance.
- No raw CNMT structure or caller-supplied “verified” flag can enter the runtime.

## Not included yet

This PR adds a Rust API, not a complete Android launch button. The SAF descriptor reader from Phase 3.23 exists, but Android still needs a JNI/FFI session entry point to pass the selected descriptor and securely supplied key material into `load_from_pfs0_source`, own the resulting runtime handle, schedule execution slices, handle pause/stop/close, and return diagnostics to the UI. No physical-device install or game-launch test is implied by CI packaging.
