# Accelerated Four-Workstream Integration

## Staging branch

`integration/accelerated-four-workstreams` is the integration target. The Android package-inspection changes are staged on a conflict-resolved branch based on that target.

## Integrated work

- Horizon phase 1.69: guest service session lifecycle and a source-verified, transport-neutral SVC 0x22 user-buffer adapter. Full HIPC/TIPC framing, named-port discovery, process handle-table wiring and complete service coverage remain separate work.
- Filesystem phase 2.02: bounds-checked PFS0 metadata parser, file-descriptor source and bounded entry streaming (256 KiB default, 1 MiB maximum chunk).
- GPU phase 2.11: bounded transactional acquisition of guest draw resources. This does not imply a complete Maxwell/NVN-to-Vulkan graphics path.
- Android phase 0.95: SAF package selection, PFS0 metadata inspection and recovery when persisted document access is revoked.

## Validation boundary

The four source branches passed their individual CI workflows. The combined integration still requires its own full regression, Android lint/unit tests and ARM64 APK build. A green CI result is not a physical Nothing Phone 3a test.

The package inspector currently reports PFS0 metadata only. XCI/HFS0 parsing, NCA decryption, CNMT/rights processing, title loading and commercial game execution are not connected. Do not describe the project as Switch-game compatible on this evidence.

This staging line is separate from `master`; no production promotion is implied.
