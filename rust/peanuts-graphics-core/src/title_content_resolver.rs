//! Authenticated association of Switch 1 Application and Patch CNMTs.
//!
//! This resolves metadata relationships only. It does not mount NCA content,
//! apply BKTR RomFS mappings, or claim that a complete updated title is ready
//! to execute. Those operations must consume the returned metadata together
//! with the corresponding package sources and independently verified content.

use crate::{
    cnmt_title_loader::VerifiedCnmt,
    title_program_loader::CNMT_CONTENT_TYPE_PROGRAM,
};

pub const APPLICATION_CONTENT_META_TYPE: u8 = 0x80;
pub const PATCH_CONTENT_META_TYPE: u8 = 0x81;
pub const MAXIMUM_PATCH_CNMT_CANDIDATES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleContentResolveError {
    ApplicationMetadataInvalid,
    TooManyPatchCandidates,
    PatchMetadataInvalid,
    ApplicationDoesNotDeclarePatch,
    PatchTitleIdMismatch { expected: u64, actual: u64 },
    NoCompatiblePatch { required_application_version: u32, base_application_version: u32 },
    AmbiguousPatchVersion(u32),
    ContentRecordCountMismatch,
    DuplicateProgramRecord { id_offset: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramMetadataSource {
    BaseApplication,
    Patch,
}

/// A validated relationship between a base Application CNMT and its selected
/// Patch CNMT. The references keep both authenticated metadata objects alive.
pub struct ResolvedTitleContent<'a> {
    application: &'a VerifiedCnmt,
    patch: Option<&'a VerifiedCnmt>,
}

impl<'a> ResolvedTitleContent<'a> {
    pub fn application(&self) -> &'a VerifiedCnmt {
        self.application
    }

    pub fn patch(&self) -> Option<&'a VerifiedCnmt> {
        self.patch
    }

    pub fn selected_patch_version(&self) -> Option<u32> {
        self.patch.map(|patch| patch.summary().version)
    }

    pub fn required_system_version(&self) -> Option<u32> {
        self.patch.map(|patch| patch.extended_metadata().required_system_version)
    }

    /// Select the CNMT which owns the requested Program record. A patch that
    /// does not ship that Program falls back to the base Program; it does not
    /// imply that the patch's RomFS/Data content has been composed.
    pub fn program_metadata_for_id_offset(
        &self,
        id_offset: u8,
    ) -> Result<(&'a VerifiedCnmt, ProgramMetadataSource), TitleContentResolveError> {
        if let Some(patch) = self.patch {
            if has_program_record(patch, id_offset)? {
                return Ok((patch, ProgramMetadataSource::Patch));
            }
        }
        if has_program_record(self.application, id_offset)? {
            return Ok((self.application, ProgramMetadataSource::BaseApplication));
        }
        // Keep the established loader's precise "not found" result at its
        // boundary; the resolver only reports duplicate/malformed metadata.
        Ok((self.application, ProgramMetadataSource::BaseApplication))
    }
}

fn has_valid_extended_header(cnmt: &VerifiedCnmt, expected_type: u8) -> bool {
    let extended = cnmt.extended_metadata();
    cnmt.summary().content_meta_type == expected_type
        && extended.content_meta_type == expected_type
        && extended.recognized_type == 1
        && extended.extended_header_validated == 1
        && extended.extended_data_size_validated == 1
        && extended.nested_extended_data_validated == 1
}

fn has_program_record(
    cnmt: &VerifiedCnmt,
    id_offset: u8,
) -> Result<bool, TitleContentResolveError> {
    if cnmt.content_records().len() != cnmt.summary().content_count {
        return Err(TitleContentResolveError::ContentRecordCountMismatch);
    }

    let mut found = false;
    for record in cnmt.content_records() {
        if record.content_type == CNMT_CONTENT_TYPE_PROGRAM && record.id_offset == id_offset {
            if found {
                return Err(TitleContentResolveError::DuplicateProgramRecord { id_offset });
            }
            found = true;
        }
    }
    Ok(found)
}

/// Associate already-authenticated Patch CNMTs with one authenticated base
/// Application CNMT. Association uses both authoritative CNMT fields:
/// Application.PatchId must equal Patch.TitleId, and Patch.ApplicationId must
/// equal Application.TitleId. Among compatible candidates, the highest
/// Patch.Version is selected. Unrelated patches are ignored.
pub fn resolve_verified_title_content<'a>(
    application: &'a VerifiedCnmt,
    patch_candidates: &'a [VerifiedCnmt],
) -> Result<ResolvedTitleContent<'a>, TitleContentResolveError> {
    if !has_valid_extended_header(application, APPLICATION_CONTENT_META_TYPE) {
        return Err(TitleContentResolveError::ApplicationMetadataInvalid);
    }
    if patch_candidates.len() > MAXIMUM_PATCH_CNMT_CANDIDATES {
        return Err(TitleContentResolveError::TooManyPatchCandidates);
    }

    let base_title_id = application.summary().title_id;
    let base_version = application.summary().version;
    let declared_patch_id = application.extended_metadata().patch_id;

    let mut selected: Option<&VerifiedCnmt> = None;
    let mut saw_too_new_requirement: Option<u32> = None;

    for candidate in patch_candidates {
        if !has_valid_extended_header(candidate, PATCH_CONTENT_META_TYPE)
            || candidate.extended_metadata().application_id == 0
        {
            return Err(TitleContentResolveError::PatchMetadataInvalid);
        }

        let patch_extended = candidate.extended_metadata();
        if patch_extended.application_id != base_title_id {
            continue;
        }

        if declared_patch_id == 0 {
            return Err(TitleContentResolveError::ApplicationDoesNotDeclarePatch);
        }

        let actual_patch_id = candidate.summary().title_id;
        if actual_patch_id != declared_patch_id {
            return Err(TitleContentResolveError::PatchTitleIdMismatch {
                expected: declared_patch_id,
                actual: actual_patch_id,
            });
        }

        if patch_extended.required_application_version > base_version {
            saw_too_new_requirement = Some(
                saw_too_new_requirement
                    .map_or(patch_extended.required_application_version, |current| {
                        current.min(patch_extended.required_application_version)
                    }),
            );
            continue;
        }

        match selected {
            None => selected = Some(candidate),
            Some(current) if candidate.summary().version > current.summary().version => {
                selected = Some(candidate);
            }
            Some(current) if candidate.summary().version == current.summary().version => {
                return Err(TitleContentResolveError::AmbiguousPatchVersion(
                    candidate.summary().version,
                ));
            }
            Some(_) => {}
        }
    }

    if let Some(required_application_version) = saw_too_new_requirement {
        if selected.is_none() {
            return Err(TitleContentResolveError::NoCompatiblePatch {
                required_application_version,
                base_application_version: base_version,
            });
        }
    }

    Ok(ResolvedTitleContent {
        application,
        patch: selected,
    })
}

pub fn abi_self_check() -> bool {
    APPLICATION_CONTENT_META_TYPE == 0x80
        && PATCH_CONTENT_META_TYPE == 0x81
        && MAXIMUM_PATCH_CNMT_CANDIDATES == 4096
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cnmt::{CnmtContentRecordFfi, CnmtSummaryFfi},
        cnmt_extended_header::CnmtExtendedMetadataSummaryFfi,
    };

    fn verified_cnmt(
        content_meta_type: u8,
        title_id: u64,
        version: u32,
        application_id: u64,
        patch_id: u64,
        required_application_version: u32,
        program_offsets: &[u8],
    ) -> VerifiedCnmt {
        let mut summary = CnmtSummaryFfi {
            title_id,
            version,
            content_meta_type,
            trailing_digest_present: 1,
            trailing_digest_verified: 1,
            ..CnmtSummaryFfi::default()
        };
        let mut content_records = Vec::new();
        for id_offset in program_offsets {
            content_records.push(CnmtContentRecordFfi {
                content_type: CNMT_CONTENT_TYPE_PROGRAM,
                id_offset: *id_offset,
                ..CnmtContentRecordFfi::default()
            });
        }
        summary.content_count = content_records.len();

        let extended = CnmtExtendedMetadataSummaryFfi {
            content_meta_type,
            recognized_type: 1,
            extended_header_validated: 1,
            extended_data_size_validated: 1,
            nested_extended_data_validated: 1,
            application_id,
            patch_id,
            required_application_version,
            required_system_version: 0x1234,
            ..CnmtExtendedMetadataSummaryFfi::default()
        };

        VerifiedCnmt::from_parts_for_tests_with_extended_metadata(
            summary,
            content_records,
            extended,
        )
    }

    #[test]
    fn selects_only_patch_that_matches_both_application_ids() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 4, 0, 0x0100_1234_0000_0800, 0, &[0]);
        let unrelated = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_9999_0000_0800, 10, 0x0100_9999_0000_0000, 0, 0, &[0]);
        let matching = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 5, 0x0100_1234_0000_0000, 0, 4, &[0]);
        let patches = vec![unrelated, matching];

        let resolved = resolve_verified_title_content(&base, &patches).unwrap();
        assert_eq!(resolved.selected_patch_version(), Some(5));
        assert_eq!(resolved.required_system_version(), Some(0x1234));
    }

    #[test]
    fn selects_highest_compatible_patch_version() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 4, 0, 0x0100_1234_0000_0800, 0, &[0]);
        let older = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 3, 0x0100_1234_0000_0000, 0, 2, &[0]);
        let newer = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 7, 0x0100_1234_0000_0000, 0, 5, &[0]);
        let patches = vec![older, newer];

        let resolved = resolve_verified_title_content(&base, &patches).unwrap();
        assert_eq!(resolved.selected_patch_version(), Some(3));
    }

    #[test]
    fn rejects_patch_title_id_that_does_not_match_application_patch_id() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 5, 0, 0x0100_1234_0000_0800, 0, &[]);
        let wrong_patch = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_1800, 7, 0x0100_1234_0000_0000, 0, 0, &[]);
        assert_eq!(
            resolve_verified_title_content(&base, &[wrong_patch]).err(),
            Some(TitleContentResolveError::PatchTitleIdMismatch {
                expected: 0x0100_1234_0000_0800,
                actual: 0x0100_1234_0000_1800,
            }),
        );
    }

    #[test]
    fn rejects_patch_that_requires_a_newer_base_application_version() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 4, 0, 0x0100_1234_0000_0800, 0, &[]);
        let patch = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 7, 0x0100_1234_0000_0000, 0, 5, &[]);
        assert_eq!(
            resolve_verified_title_content(&base, &[patch]).err(),
            Some(TitleContentResolveError::NoCompatiblePatch {
                required_application_version: 5,
                base_application_version: 4,
            }),
        );
    }

    #[test]
    fn rejects_duplicate_patch_versions_instead_of_choosing_arbitrarily() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 5, 0, 0x0100_1234_0000_0800, 0, &[]);
        let first = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 7, 0x0100_1234_0000_0000, 0, 4, &[]);
        let second = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 7, 0x0100_1234_0000_0000, 0, 4, &[]);
        assert_eq!(
            resolve_verified_title_content(&base, &[first, second]).err(),
            Some(TitleContentResolveError::AmbiguousPatchVersion(7)),
        );
    }

    #[test]
    fn selects_patch_program_metadata_and_falls_back_when_absent() {
        let base = verified_cnmt(APPLICATION_CONTENT_META_TYPE, 0x0100_1234_0000_0000, 5, 0, 0x0100_1234_0000_0800, 0, &[0]);
        let patch = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 7, 0x0100_1234_0000_0000, 0, 4, &[0]);
        let resolved = resolve_verified_title_content(&base, &[patch]).unwrap();
        let (selected, source) = resolved.program_metadata_for_id_offset(0).unwrap();
        assert_eq!(source, ProgramMetadataSource::Patch);
        assert_eq!(selected.summary().content_meta_type, PATCH_CONTENT_META_TYPE);

        let data_only_patch = verified_cnmt(PATCH_CONTENT_META_TYPE, 0x0100_1234_0000_0800, 8, 0x0100_1234_0000_0000, 0, 4, &[]);
        let resolved = resolve_verified_title_content(&base, &[data_only_patch]).unwrap();
        let (selected, source) = resolved.program_metadata_for_id_offset(0).unwrap();
        assert_eq!(source, ProgramMetadataSource::BaseApplication);
        assert_eq!(selected.summary().content_meta_type, APPLICATION_CONTENT_META_TYPE);
    }

    #[test]
    fn rejects_wrong_cnmt_types_and_unvalidated_extended_headers() {
        let mut summary = CnmtSummaryFfi {
            title_id: 0x0100_1234_0000_0000,
            version: 1,
            content_meta_type: 0x82,
            ..CnmtSummaryFfi::default()
        };
        let invalid_application = VerifiedCnmt::from_parts_for_tests_with_extended_metadata(
            summary,
            Vec::new(),
            CnmtExtendedMetadataSummaryFfi::default(),
        );
        assert_eq!(
            resolve_verified_title_content(&invalid_application, &[]).err(),
            Some(TitleContentResolveError::ApplicationMetadataInvalid),
        );

        summary.content_meta_type = APPLICATION_CONTENT_META_TYPE;
        let valid_type_unvalidated = VerifiedCnmt::from_parts_for_tests_with_extended_metadata(
            summary,
            Vec::new(),
            CnmtExtendedMetadataSummaryFfi::default(),
        );
        assert_eq!(
            resolve_verified_title_content(&valid_type_unvalidated, &[]).err(),
            Some(TitleContentResolveError::ApplicationMetadataInvalid),
        );
    }
}
