# Phase 3.23 — Rust-owned Android package-descriptor ingress

## Objective

Move the NSP/XCI container inspection boundary behind a Rust-owned random-access source so Android document-provider files can be examined without copying the full package into memory.

## Implementation

- Android obtains a read-only SAF file descriptor as before.
- JNI duplicates the descriptor; ownership of only that duplicate is transferred to Rust.
- Rust wraps the descriptor in the existing fingerprinted `FileSource`, which uses bounded random-access reads and detects source replacement or ordinary mutation during inspection.
- Rust parses NSP/PFS0 and XCI/HFS0 with the existing package readers.
- The Activity runs a differential check against the previous Android-side package reader. It only reports package inspection as successful when both readers agree on the format and key metadata/hash counters.
- The Rust FFI closes its owned descriptor on success and error paths, including a null-output call.

## Regression coverage

The Rust module includes tests for a synthetic one-entry PFS0/NCA package, invalid descriptors, unsupported package magic, null output handling, and the report ABI layout. The existing unified Android diagnostic suite now includes a dedicated Rust SAF-descriptor inspection check.

## Explicit boundaries

This milestone does **not** claim full retail XCI CardHeader RSA authentication, NCA decryption, metadata-NCA discovery, CNMT loading from a selected NSP/XCI, title-key/ticket processing, or actual game execution.

The Phase 3.22 authenticated title runtime still requires a `VerifiedCnmt` produced by the verified metadata-NCA loader. This PR creates the Rust-owned outer-package descriptor path needed for that next integration; it does not bypass the typed verification boundary or launch a package directly.

The existing Kotlin Activity remains the installed launcher. This work does not yet replace it with the Rust NativeActivity shell.
