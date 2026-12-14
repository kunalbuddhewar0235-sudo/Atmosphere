# Phase 0.98 — clear stale SAF selection after NCA read revocation

## Bug found

The PFS0 inspection path already cleared the selected URI and persisted preference
when it caught `SecurityException`. The independent Phase 0.97 NCA-header read
caught the same revocation but only updated the diagnostic text. If access was
revoked after PFS0 passed and before the NCA read, a stale URI could remain in
SharedPreferences and be retried after Activity recreation.

## Fix

The Phase 0.97 read path now applies the same fail-closed invalidation as PFS0:
set the permission-lost state, clear the in-memory selection, and remove the
saved URI. The user must explicitly select the document again to restore access.

## Existing device evidence

On the Nothing Phone 3a / Android 17 (API 37), the user ran:
- PFS0 inspection successfully after reselecting the NSP (7 entries, 5 NCA files).
- The 0xC00 / 3072-byte encrypted NCA header-region read successfully after
  restoring document access.
- The permission-revocation flow, including stale saved URI detection and
  clearing, successfully.

Those tests verify the current happy-path recovery lifecycle. The new specific
race case (revocation after PFS0 passes but before the Phase 0.97 read) still
requires a fresh on-device run of this updated APK.

## Boundary

No change to document-provider parsing, PFS0/NCA formats, decryption, CNMT,
rights processing, or title launch. No game compatibility claim is implied.
