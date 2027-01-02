//! Authenticated discovery of Patch CNMTs from a separate NSP/PFS0 package.
//!
//! Returned CNMTs have passed the same production Meta-NCA authentication,
//! section-integrity and CNMT validation path as base Application metadata.
//! This module does not mount patch content or apply BKTR filesystem mappings.

use crate::{
    cnmt_catalog::{is_canonical_metadata_nca_entry_name, is_canonical_nca_entry_name},
    cnmt_title_loader::{
        load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca,
        load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools,
        VerifiedCnmt, VerifiedCnmtLoadError,
    },
    guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation},
    nca_filesystem::{
        inspect_nca_header_metadata,
        with_authenticated_metadata_nca_filesystem_from_package_entry,
        with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools,
        NcaFilesystemOpenError, NCA_CONTENT_TYPE_META,
    },
    package::{pfs0::{Pfs0Archive, Pfs0Error}, ReadAt},
};

pub const MAXIMUM_PATCH_METADATA_NCA_CANDIDATES: usize = 4096;
pub const PATCH_CONTENT_META_TYPE: u8 = 0x81;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatchMetadataDiscoveryError {
    Pfs0(Pfs0Error),
    NoNcaCandidates,
    TooManyCandidates,
    CandidateHeader(NcaFilesystemOpenError),
    NcaFilesystem(NcaFilesystemOpenError),
    Cnmt(VerifiedCnmtLoadError),
    InvalidPatchMetadata,
    NoPatchContentMeta { authenticated_meta_count: usize },
    MemoryPool(GuestMemoryPoolError),
    AllocationFailure,
}

/// Owned authenticated Patch CNMTs discovered in one PFS0 package. The
/// accounting reservations cover the returned vector slots and the companion
/// reservation vector while the set remains alive.
pub struct VerifiedPatchMetadataSet {
    candidates: Vec<VerifiedCnmt>,
    _metadata_reservations: Vec<PoolReservation>,
}

impl VerifiedPatchMetadataSet {
    pub fn candidates(&self) -> &[VerifiedCnmt] {
        &self.candidates
    }

    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }
}

fn discover_inner(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<VerifiedPatchMetadataSet, PatchMetadataDiscoveryError> {
    let package = match memory_pools {
        Some(pools) => Pfs0Archive::parse_with_memory_pools(source, pools),
        None => Pfs0Archive::parse(source),
    }.map_err(PatchMetadataDiscoveryError::Pfs0)?;

    let mut candidates = Vec::new();
    let mut metadata_reservations = Vec::new();
    let mut scanned = 0usize;
    let mut authenticated_meta_count = 0usize;

    for entry in package.entries() {
        if !is_canonical_nca_entry_name(&entry.name)
            && !is_canonical_metadata_nca_entry_name(&entry.name)
        {
            continue;
        }
        if scanned == MAXIMUM_PATCH_METADATA_NCA_CANDIDATES {
            return Err(PatchMetadataDiscoveryError::TooManyCandidates);
        }
        scanned += 1;

        let entry_source = package.entry_source(&entry.name)
            .map_err(PatchMetadataDiscoveryError::Pfs0)?;
        let (metadata, _) = inspect_nca_header_metadata(&entry_source, prod_keys_contents)
            .map_err(PatchMetadataDiscoveryError::CandidateHeader)?;
        if metadata.content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        let result = match memory_pools {
            Some(pools) => with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                pools,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools(
                        authenticated_meta,
                        pools,
                        &entry.name,
                    )
                },
            ),
            None => with_authenticated_metadata_nca_filesystem_from_package_entry(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca(
                        authenticated_meta,
                        &entry.name,
                    )
                },
            ),
        };
        let cnmt = result.map_err(PatchMetadataDiscoveryError::NcaFilesystem)?
            .map_err(PatchMetadataDiscoveryError::Cnmt)?;
        authenticated_meta_count += 1;

        if cnmt.summary().content_meta_type != PATCH_CONTENT_META_TYPE {
            continue;
        }

        let extended = cnmt.extended_metadata();
        if extended.content_meta_type != PATCH_CONTENT_META_TYPE
            || extended.recognized_type != 1
            || extended.extended_header_validated != 1
            || extended.extended_data_size_validated != 1
            || extended.nested_extended_data_validated != 1
            || extended.application_id == 0
        {
            return Err(PatchMetadataDiscoveryError::InvalidPatchMetadata);
        }

        candidates.try_reserve_exact(1)
            .map_err(|_| PatchMetadataDiscoveryError::AllocationFailure)?;
        if memory_pools.is_some() {
            metadata_reservations.try_reserve_exact(1)
                .map_err(|_| PatchMetadataDiscoveryError::AllocationFailure)?;
        }
        let reservation = match memory_pools {
            Some(pools) => {
                let bytes = core::mem::size_of::<VerifiedCnmt>()
                    .checked_add(core::mem::size_of::<PoolReservation>())
                    .and_then(|value| value.checked_add(2 * core::mem::size_of::<usize>()))
                    .and_then(|value| u64::try_from(value).ok())
                    .ok_or(PatchMetadataDiscoveryError::AllocationFailure)?;
                Some(pools.reserve_system_temporary(bytes)
                    .map_err(PatchMetadataDiscoveryError::MemoryPool)?)
            }
            None => None,
        };
        candidates.push(cnmt);
        if let Some(reservation) = reservation {
            metadata_reservations.push(reservation);
        }
    }

    if scanned == 0 {
        return Err(PatchMetadataDiscoveryError::NoNcaCandidates);
    }
    if candidates.is_empty() {
        return Err(PatchMetadataDiscoveryError::NoPatchContentMeta {
            authenticated_meta_count,
        });
    }

    Ok(VerifiedPatchMetadataSet {
        candidates,
        _metadata_reservations: metadata_reservations,
    })
}

/// Discover every independently authenticated Patch CNMT in an NSP/PFS0.
/// A separate update NSP can therefore be scanned without trying to select a
/// base Application CNMT from that update-only package.
pub fn discover_verified_patch_cnmts_from_pfs0_package(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<VerifiedPatchMetadataSet, PatchMetadataDiscoveryError> {
    discover_inner(source, prod_keys_contents, title_keys_contents, filesystem_index, None)
}

/// Pool-accounted counterpart used by production title loading.
pub fn discover_verified_patch_cnmts_from_pfs0_package_with_memory_pools(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: &GuestMemoryPools,
) -> Result<VerifiedPatchMetadataSet, PatchMetadataDiscoveryError> {
    discover_inner(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        Some(memory_pools),
    )
}

pub fn abi_self_check() -> bool {
    MAXIMUM_PATCH_METADATA_NCA_CANDIDATES == 4096
        && PATCH_CONTENT_META_TYPE == 0x81
}
