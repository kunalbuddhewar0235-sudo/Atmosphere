# Phase 1.77 — clear revoked SAF package selection on NCA read

## Bug

The NCA header-region read caught `SecurityException` and displayed a permission-lost message, but left the selected package URI persisted. This race can occur after PFS0 metadata inspection succeeds and the document provider revokes access before the separate NCA read.

## Fix

The NCA read permission-failure path now:
- marks package restore permission as lost;
- clears the in-memory selected package URI; and
- removes the persisted package URI through the existing cleanup helper.

The UI callback already checks the package operation generation and selected URI before applying the report, so a late failure from an older selection cannot clear a newly selected document.

## Scope and validation

This is fail-closed SAF selection lifecycle handling only. It does not change PFS0/NCA parsing, encryption, signature verification, CNMT rights handling, ExeFS extraction, or title launch. The specific revocation-between-PFS0-and-NCA-read case still requires an on-device negative-control test on the new APK.
