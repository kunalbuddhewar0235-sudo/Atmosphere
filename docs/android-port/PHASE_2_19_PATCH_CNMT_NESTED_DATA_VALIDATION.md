# Phase 2.19 — Patch CNMT nested extended-data validation

## Scope

This phase extends the packaged-CNMT parser with bounded structural validation of the Patch (0x81) extended-data region. It does not install content or execute patch instructions.

The layouts and traversal order follow the repository's Atmosphère NCM definitions in `ncm_content_meta_extended_data.hpp` and `ncm_content_meta.hpp`.

## Source-defined table order

The Patch extended-data region begins with the 0x1C-byte `PatchMetaExtendedDataHeader` and then contains:

1. `PatchHistoryHeader[history_count]`
2. `PatchDeltaHistory[delta_history_count]`
3. `PatchDeltaHeader[delta_count]`
4. `FragmentSet[fragment_set_count]`
5. `ContentInfo[history_content_total_count]`
6. `PackagedContentInfo[delta_content_total_count]`
7. `FragmentIndicator[sum(FragmentSet.fragment_count)]`

The reader uses the source-defined structure extents: PatchHistoryHeader 0x38 bytes, PatchDeltaHistory 0x28, PatchDeltaHeader 0x28, FragmentSet 0x34, ContentInfo 0x18, PackagedContentInfo 0x38, and FragmentIndicator 4 bytes.

## Validation performed

- Each count-derived table extent is calculated with checked multiplication and addition before any record field is read.
- Every table must fit inside the supplied bounded CNMT extended-data span.
- Sum of PatchHistoryHeader content counts must equal `history_content_total_count`.
- Sum of PatchDeltaHeader content counts must equal `delta_content_total_count`.
- Sum of PatchDeltaHeader fragment-set counts must equal `fragment_set_count`.
- Sum of FragmentSet fragment counts determines the final indicator-table extent.
- The final indicator table must consume the remainder exactly; truncation and unexplained trailing bytes are rejected.
- The validator does not allocate from untrusted count fields and does not invoke Atmosphère's unchecked mapped-memory accessor.

A structurally empty Patch extended-data region is represented by a valid 0x1C-byte header with zero counts. A Patch with no extended-data bytes remains valid when its fixed header declares zero.

## Integration

The Patch nested validator runs only after NCA Sign1 and section-integrity checks, PFS0 extraction, structural CNMT parsing, and trailing CNMT SHA-256 verification. Malformed nested tables return `cnmtExtendedMetadataInvalid` and parsed metadata is not published.

JNI includes the aggregate table counts in the package-inspection JSON report. The Android status text shows Patch table totals when inspecting Patch CNMT metadata.

## Deliberate limitations

This is structural validation only. It does not validate history digest contents, interpret historical content identities, cross-check referenced content IDs against package entries, validate every reserved field, or execute patch fragments. Delta (0x83) nested data remains opaque until its standalone serialized layout is independently implemented. DataPatch (0x84), rights/tickets, NCA AES-CTR-Ex, sparse/patch/compression storage, ExeFS/RomFS extraction, guest startup, complete Horizon services, complete shader translation and commercial game launch remain unfinished.

No physical-device tests are part of this phase. Comprehensive device validation stays deferred until the complete application is ready.
