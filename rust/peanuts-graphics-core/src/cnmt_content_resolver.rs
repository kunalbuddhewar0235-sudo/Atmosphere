//! Resolves authenticated base, update and add-on CNMT relationships.
//!
//! This module performs title-identity and version selection only. It does not
//! claim to install, merge delta fragments, or expose DLC files through Horizon
//! file-system services. Callers must separately validate package catalogs and
//! NCA content hashes before using the returned package indices.

use crate::cnmt_title_loader::VerifiedCnmt;

pub const CNMT_TYPE_APPLICATION: u8 = 0x80;
pub const CNMT_TYPE_PATCH: u8 = 0x81;
pub const CNMT_TYPE_ADD_ON_CONTENT: u8 = 0x82;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContentSetResolutionError {
    BaseIsNotApplication { found_type: u8 },
    BaseMetadataNotAuthenticated,
    BaseExtendedHeaderNotValidated,
    UpdateIsNotPatch { package_index: usize, found_type: u8 },
    UpdateMetadataNotAuthenticated { package_index: usize },
    UpdateExtendedHeaderNotValidated { package_index: usize },
    UpdateApplicationMismatch { package_index: usize, expected_application_id: u64, actual_application_id: u64 },
    UpdatePatchIdMismatch { package_index: usize, expected_patch_id: u64, actual_patch_id: u64 },
    UpdatePatchIdNotDeclared,
    DuplicateUpdateVersion { version: u32 },
    AddOnIsNotAddOnContent { package_index: usize, found_type: u8 },
    AddOnMetadataNotAuthenticated { package_index: usize },
    AddOnExtendedHeaderNotValidated { package_index: usize },
    AddOnApplicationMismatch { package_index: usize, expected_application_id: u64, actual_application_id: u64 },
    DuplicateAddOnVersion { title_id: u64, version: u32 },
    AllocationFailure,
}

/// A selected add-on package. package_index refers to the caller's add_ons slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedAddOnContent {
    pub package_index: usize,
    pub title_id: u64,
    pub version: u32,
}

/// Deterministic resolution for one authenticated base application package.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedTitleContentSet {
    pub application_id: u64,
    pub base_version: u32,
    pub patch_id: u64,
    /// Index in the supplied update package slice, or None to run the base.
    pub update_package_index: Option<usize>,
    pub update_version: Option<u32>,
    /// One highest-version package per AddOnContent title ID.
    pub add_ons: Vec<ResolvedAddOnContent>,
}

fn metadata_is_authenticated(cnmt: &VerifiedCnmt) -> bool {
    cnmt.summary().trailing_digest_present == 1
        && cnmt.summary().trailing_digest_verified == 1
}

fn known_extended_header_is_valid(cnmt: &VerifiedCnmt) -> bool {
    cnmt.extended_metadata().recognized_type == 1
        && cnmt.extended_metadata().extended_header_validated == 1
        && cnmt.extended_metadata().extended_data_size_validated == 1
        && cnmt.extended_metadata().nested_extended_data_validated == 1
}

/// Resolve one base Application CNMT with zero or more independently verified
/// Patch and AddOnContent CNMTs.
///
/// Updates are bound by the base application's declared PatchId and the Patch
/// CNMT's ApplicationId. The highest authenticated Patch version wins.
/// Add-ons are bound by ApplicationId and grouped by title ID; highest version
/// wins for each group. A mismatched selected package is rejected.
pub fn resolve_verified_content_set(
    base: &VerifiedCnmt,
    updates: &[&VerifiedCnmt],
    add_ons: &[&VerifiedCnmt],
) -> Result<ResolvedTitleContentSet, ContentSetResolutionError> {
    let base_type = base.summary().content_meta_type;
    if base_type != CNMT_TYPE_APPLICATION {
        return Err(ContentSetResolutionError::BaseIsNotApplication { found_type: base_type });
    }
    if !metadata_is_authenticated(base) {
        return Err(ContentSetResolutionError::BaseMetadataNotAuthenticated);
    }
    if !known_extended_header_is_valid(base) {
        return Err(ContentSetResolutionError::BaseExtendedHeaderNotValidated);
    }

    let application_id = base.summary().title_id;
    let patch_id = base.extended_metadata().patch_id;
    let mut selected_update: Option<(usize, u32)> = None;

    for (package_index, update) in updates.iter().copied().enumerate() {
        let found_type = update.summary().content_meta_type;
        if found_type != CNMT_TYPE_PATCH {
            return Err(ContentSetResolutionError::UpdateIsNotPatch { package_index, found_type });
        }
        if !metadata_is_authenticated(update) {
            return Err(ContentSetResolutionError::UpdateMetadataNotAuthenticated { package_index });
        }
        if !known_extended_header_is_valid(update) {
            return Err(ContentSetResolutionError::UpdateExtendedHeaderNotValidated { package_index });
        }

        let actual_application_id = update.extended_metadata().application_id;
        if actual_application_id != application_id {
            return Err(ContentSetResolutionError::UpdateApplicationMismatch {
                package_index,
                expected_application_id: application_id,
                actual_application_id,
            });
        }
        if patch_id == 0 {
            return Err(ContentSetResolutionError::UpdatePatchIdNotDeclared);
        }
        let actual_patch_id = update.summary().title_id;
        if actual_patch_id != patch_id {
            return Err(ContentSetResolutionError::UpdatePatchIdMismatch {
                package_index,
                expected_patch_id: patch_id,
                actual_patch_id,
            });
        }

        let version = update.summary().version;
        match selected_update {
            None => selected_update = Some((package_index, version)),
            Some((_, selected_version)) if version > selected_version => {
                selected_update = Some((package_index, version));
            }
            Some((_, selected_version)) if version == selected_version => {
                return Err(ContentSetResolutionError::DuplicateUpdateVersion { version });
            }
            Some(_) => {}
        }
    }

    let mut resolved_add_ons: Vec<ResolvedAddOnContent> = Vec::new();
    resolved_add_ons.try_reserve_exact(add_ons.len())
        .map_err(|_| ContentSetResolutionError::AllocationFailure)?;

    for (package_index, add_on) in add_ons.iter().copied().enumerate() {
        let found_type = add_on.summary().content_meta_type;
        if found_type != CNMT_TYPE_ADD_ON_CONTENT {
            return Err(ContentSetResolutionError::AddOnIsNotAddOnContent { package_index, found_type });
        }
        if !metadata_is_authenticated(add_on) {
            return Err(ContentSetResolutionError::AddOnMetadataNotAuthenticated { package_index });
        }
        if !known_extended_header_is_valid(add_on) {
            return Err(ContentSetResolutionError::AddOnExtendedHeaderNotValidated { package_index });
        }
        let actual_application_id = add_on.extended_metadata().application_id;
        if actual_application_id != application_id {
            return Err(ContentSetResolutionError::AddOnApplicationMismatch {
                package_index,
                expected_application_id: application_id,
                actual_application_id,
            });
        }

        let title_id = add_on.summary().title_id;
        let version = add_on.summary().version;
        if let Some(existing) = resolved_add_ons.iter_mut().find(|entry| entry.title_id == title_id) {
            if version > existing.version {
                *existing = ResolvedAddOnContent { package_index, title_id, version };
            } else if version == existing.version {
                return Err(ContentSetResolutionError::DuplicateAddOnVersion { title_id, version });
            }
        } else {
            resolved_add_ons.push(ResolvedAddOnContent { package_index, title_id, version });
        }
    }

    resolved_add_ons.sort_by_key(|entry| entry.title_id);
    Ok(ResolvedTitleContentSet {
        application_id,
        base_version: base.summary().version,
        patch_id,
        update_package_index: selected_update.map(|selection| selection.0),
        update_version: selected_update.map(|selection| selection.1),
        add_ons: resolved_add_ons,
    })
}

pub fn abi_self_check() -> bool {
    CNMT_TYPE_APPLICATION == 0x80 && CNMT_TYPE_PATCH == 0x81 && CNMT_TYPE_ADD_ON_CONTENT == 0x82
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cnmt::CnmtSummaryFfi, cnmt_extended_header::CnmtExtendedMetadataSummaryFfi};

    fn verified(title_id: u64, version: u32, meta_type: u8, application_id: u64, patch_id: u64) -> VerifiedCnmt {
        VerifiedCnmt::from_parts_for_tests_with_extended_metadata(
            CnmtSummaryFfi {
                title_id,
                version,
                content_meta_type: meta_type,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..CnmtSummaryFfi::default()
            },
            CnmtExtendedMetadataSummaryFfi {
                content_meta_type: meta_type,
                recognized_type: 1,
                extended_header_validated: 1,
                extended_data_size_validated: 1,
                nested_extended_data_validated: 1,
                application_id,
                patch_id,
                ..CnmtExtendedMetadataSummaryFfi::default()
            },
            Vec::new(),
            Vec::new(),
        )
    }

    #[test]
    fn resolves_highest_update_and_latest_version_of_each_addon() {
        let base = verified(0x0100_0000_0000_1000, 1, CNMT_TYPE_APPLICATION, 0, 0x0100_0000_0000_1800);
        let update_v1 = verified(0x0100_0000_0000_1800, 1, CNMT_TYPE_PATCH, base.summary().title_id, 0);
        let update_v3 = verified(0x0100_0000_0000_1800, 3, CNMT_TYPE_PATCH, base.summary().title_id, 0);
        let addon_a_v1 = verified(0x0100_0000_0000_1001, 1, CNMT_TYPE_ADD_ON_CONTENT, base.summary().title_id, 0);
        let addon_a_v2 = verified(0x0100_0000_0000_1001, 2, CNMT_TYPE_ADD_ON_CONTENT, base.summary().title_id, 0);
        let addon_b = verified(0x0100_0000_0000_1002, 1, CNMT_TYPE_ADD_ON_CONTENT, base.summary().title_id, 0);

        let resolved = resolve_verified_content_set(
            &base,
            &[&update_v1, &update_v3],
            &[&addon_a_v1, &addon_b, &addon_a_v2],
        ).unwrap();
        assert_eq!(resolved.application_id, base.summary().title_id);
        assert_eq!(resolved.base_version, 1);
        assert_eq!(resolved.patch_id, 0x0100_0000_0000_1800);
        assert_eq!(resolved.update_package_index, Some(1));
        assert_eq!(resolved.update_version, Some(3));
        assert_eq!(resolved.add_ons, vec![
            ResolvedAddOnContent { package_index: 2, title_id: 0x0100_0000_0000_1001, version: 2 },
            ResolvedAddOnContent { package_index: 1, title_id: 0x0100_0000_0000_1002, version: 1 },
        ]);
    }

    #[test]
    fn rejects_wrong_application_and_patch_ids() {
        let base = verified(0x1000, 1, CNMT_TYPE_APPLICATION, 0, 0x1800);
        let wrong_application = verified(0x1800, 2, CNMT_TYPE_PATCH, 0x2000, 0);
        assert!(matches!(
            resolve_verified_content_set(&base, &[&wrong_application], &[]),
            Err(ContentSetResolutionError::UpdateApplicationMismatch { .. })
        ));
        let wrong_patch_id = verified(0x1801, 2, CNMT_TYPE_PATCH, 0x1000, 0);
        assert!(matches!(
            resolve_verified_content_set(&base, &[&wrong_patch_id], &[]),
            Err(ContentSetResolutionError::UpdatePatchIdMismatch { .. })
        ));
    }

    #[test]
    fn rejects_addons_for_a_different_application() {
        let base = verified(0x1000, 1, CNMT_TYPE_APPLICATION, 0, 0);
        let addon = verified(0x1001, 1, CNMT_TYPE_ADD_ON_CONTENT, 0x2000, 0);
        assert!(matches!(
            resolve_verified_content_set(&base, &[], &[&addon]),
            Err(ContentSetResolutionError::AddOnApplicationMismatch { .. })
        ));
    }

    #[test]
    fn rejects_duplicate_versions_and_unverified_metadata() {
        let base = verified(0x1000, 1, CNMT_TYPE_APPLICATION, 0, 0x1800);
        let update_a = verified(0x1800, 2, CNMT_TYPE_PATCH, 0x1000, 0);
        let update_b = verified(0x1800, 2, CNMT_TYPE_PATCH, 0x1000, 0);
        assert_eq!(
            resolve_verified_content_set(&base, &[&update_a, &update_b], &[]),
            Err(ContentSetResolutionError::DuplicateUpdateVersion { version: 2 })
        );
        let unverified = VerifiedCnmt::from_parts_for_tests_with_extended_metadata(
            CnmtSummaryFfi {
                title_id: 0x1000,
                version: 1,
                content_meta_type: CNMT_TYPE_APPLICATION,
                trailing_digest_present: 1,
                trailing_digest_verified: 0,
                ..CnmtSummaryFfi::default()
            },
            base.extended_metadata().clone(),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            resolve_verified_content_set(&unverified, &[], &[]),
            Err(ContentSetResolutionError::BaseMetadataNotAuthenticated)
        );
    }

    #[test]
    fn rejects_update_when_base_declares_no_patch_id_and_deduplicates_addons_by_version() {
        let base = verified(0x1000, 1, CNMT_TYPE_APPLICATION, 0, 0);
        let update = verified(0x1800, 1, CNMT_TYPE_PATCH, 0x1000, 0);
        assert_eq!(
            resolve_verified_content_set(&base, &[&update], &[]),
            Err(ContentSetResolutionError::UpdatePatchIdNotDeclared)
        );
        let base_with_patch = verified(0x1000, 1, CNMT_TYPE_APPLICATION, 0, 0x1800);
        let first = verified(0x1001, 1, CNMT_TYPE_ADD_ON_CONTENT, 0x1000, 0);
        let second = verified(0x1001, 2, CNMT_TYPE_ADD_ON_CONTENT, 0x1000, 0);
        let resolved = resolve_verified_content_set(&base_with_patch, &[], &[&first, &second]).unwrap();
        assert_eq!(resolved.add_ons.len(), 1);
        assert_eq!(resolved.add_ons[0].version, 2);
        assert_eq!(resolved.add_ons[0].package_index, 1);
    }
}
