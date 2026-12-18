# Phase 2.22 — Explicit full CNMT content verification

The package screen exposes a separate **Verify All CNMT Content** action. Selecting an NSP/XCI continues to perform container and metadata inspection only; it does not trigger a payload scan.

The action reuses the authenticated Meta-NCA/CNMT path, reconciles the CNMT content IDs and declared sizes against the package catalog, then streams each referenced NCA entry through the container-agnostic SHA-256 verifier. PFS0 entries in NSP and secure HFS0 entries in XCI use the same bounded ReadOnlyByteSource interface.

The verifier uses its default bounded chunk size (at most 1 MiB) and does not materialize complete NCA files. The report includes the verification status, verified-record count, total record count, and bytes hashed. A digest mismatch, missing entry, size mismatch, invalidated source, or allocation/stream failure prevents a PASS result.

This operation verifies the CNMT-declared complete NCA payload hashes as stored in the package. It does not decrypt NCAs, resolve tickets/title rights, extract ExeFS/RomFS, initialize a Horizon title process, or launch a game. It currently runs as a background Android worker and reports aggregate results when complete; per-entry progress and cooperative cancellation remain follow-up work.
