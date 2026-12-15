# Phase 0.98 — PFS0 document-selection worker generation guard

## Bug

PFS0 inspection and encrypted NCA-header reads run on background workers. A document-provider read can finish after the user has selected a different package. Without a generation/URI check, an older worker could overwrite the newer selection's status, or an old permission exception could clear the newly selected URI.

## Change

- Increment a package-selection generation for each new PFS0 inspection.
- Capture the generation and selected URI for the PFS0 metadata worker and encrypted-header read worker.
- Apply UI updates only if both generation and URI still match.
- Defer persisted-permission cleanup to the UI completion path and only perform it for the current selected document.

## Scope

This prevents stale asynchronous UI/result mutation. It does not change PFS0 parsing, grant additional provider permissions or bypass Android SAF permission revocation.
