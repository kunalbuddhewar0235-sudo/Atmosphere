# Phase 0.98 — clear stale SAF selection after NCA read revocation

## Finding

The Phase 0.97 NCA encrypted-header reader converted a revoked SAF permission into a visible error, but it left the invalid URI in memory and in the persisted package-selection preference. A later button tap could retry the stale selection instead of forcing a clean re-pick.

## Correction

The NCA read SecurityException handler now invokes a shared permission-loss helper. It marks the permission-loss state, clears the in-memory selected URI and removes the persisted URI preference. The UI continues to instruct the user to select the NSP again. The existing PFS0 path retains its current cleanup behavior.

## Scope and privacy

No URI, title key, key file or cryptographic material is logged. This does not implement NCA decryption, key derivation, signature verification, CNMT, ExeFS extraction or title launch.
