//! Authenticated metadata-NCA discovery for NSP/PFS0 and XCI secure partitions.
//!
//! Candidate discovery is only a hinting step: the NCA header is decrypted to
//! inspect its content-type byte, but no candidate is trusted on that basis.
//! A selected Meta NCA must then pass production Sign1 verification and the
//! NCA filesystem's hierarchical SHA-256 verification before its unique CNMT
//! entry is accepted after its own trailing digest and structural checks.

use crate::guest_memory_pools::GuestMemoryPools;

use crate::{
    cnmt_catalog::is_canonical_nca_entry_name,
    cnmt_title_loader::{
        load_verified_cnmt_from_nca_pfs0_auto,
        load_verified_cnmt_from_nca_pfs0_auto_with_memory_pools,
        VerifiedCnmt, VerifiedCnmtLoadError,
    },
    nca_filesystem::{
        inspect_nca_content_type, with_authenticated_metadata_nca_filesystem_from_package_entry,
        with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools,
        NcaFilesystemOpenError, NCA_CONTENT_TYPE_META,
    },
    package::{
        pfs0::{Pfs0Archive, Pfs0Error},
        xci::{XciError, XciReader},
        ReadAt,
    },
};

/// A hard work bound for a package scan. NCA headers are small, but each Meta
/// candidate can trigger RSA verification and a complete section hash-tree
/// walk, so pathological archives must not cause unbounded cryptographic work.
pub const MAXIMUM_METADATA_NCA_CANDIDATES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataNcaDiscoveryError {
    Pfs0(Pfs0Error),
    Xci(XciError),
    NoNcaCandidates,
    TooManyNcaCandidates,
    NoAuthenticatedMetadataNca {
        candidates_scanned: usize,
        first_header_error: Option<NcaFilesystemOpenError>,
    },
    MultipleAuthenticatedMetadataNcas,
    NcaFilesystem(NcaFilesystemOpenError),
    Cnmt(VerifiedCnmtLoadError),
}

/// Discover and authenticate the unique metadata NCA in an NSP/PFS0 package.
///
/// Only canonical lower-case content-ID NCA names are examined. The content
/// type byte is used to avoid RSA work on ordinary Program/Control/Data NCAs,
/// but a Meta candidate is returned only after production header Sign1,
/// section HTree integrity, a unique CNMT filename, CNMT digest verification,
/// and CNMT structural parsing all pass.
///
/// A rights-ID protected metadata section requires an explicit caller-supplied
/// title.keys byte map. No platform keys or ticket credentials are inferred.
pub fn discover_verified_cnmt_from_pfs0_package(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    discover_verified_cnmt_from_pfs0_package_inner(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        None,
    )
}

/// Pool-aware metadata discovery for production title loading.
pub fn discover_verified_cnmt_from_pfs0_package_with_memory_pools(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: &GuestMemoryPools,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    discover_verified_cnmt_from_pfs0_package_inner(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        Some(memory_pools),
    )
}

fn discover_verified_cnmt_from_pfs0_package_inner(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    let package = match memory_pools {
        Some(pools) => Pfs0Archive::parse_with_memory_pools(source, pools),
        None => Pfs0Archive::parse(source),
    }
    .map_err(MetadataNcaDiscoveryError::Pfs0)?;
    let mut candidates_scanned = 0usize;
    let mut first_header_error = None;
    let mut selected: Option<VerifiedCnmt> = None;

    for entry in package.entries() {
        if !is_canonical_nca_entry_name(&entry.name) {
            continue;
        }
        if candidates_scanned == MAXIMUM_METADATA_NCA_CANDIDATES {
            return Err(MetadataNcaDiscoveryError::TooManyNcaCandidates);
        }
        candidates_scanned += 1;

        let entry_source = package
            .entry_source(&entry.name)
            .map_err(MetadataNcaDiscoveryError::Pfs0)?;
        let content_type = match inspect_nca_content_type(&entry_source, prod_keys_contents) {
            Ok(content_type) => content_type,
            Err(error) => {
                if first_header_error.is_none() {
                    first_header_error = Some(error);
                }
                continue;
            }
        };
        if content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        let cnmt = match memory_pools {
            Some(pools) => with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                pools,
                |verified_data, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_with_memory_pools(verified_data, pools)
                },
            ),
            None => with_authenticated_metadata_nca_filesystem_from_package_entry(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                |verified_data, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto(verified_data)
                },
            ),
        }
        .map_err(MetadataNcaDiscoveryError::NcaFilesystem)?
        .map_err(MetadataNcaDiscoveryError::Cnmt)?;

        if selected.is_some() {
            return Err(MetadataNcaDiscoveryError::MultipleAuthenticatedMetadataNcas);
        }
        selected = Some(cnmt);
    }

    if candidates_scanned == 0 {
        return Err(MetadataNcaDiscoveryError::NoNcaCandidates);
    }
    selected.ok_or(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
        candidates_scanned,
        first_header_error,
    })
}

/// Discover and authenticate the unique metadata NCA in an XCI secure
/// partition. XciReader first verifies the card structure, root HFS0 header
/// digest, root partition hashes, and secure-entry hashed prefixes; the
/// metadata NCA is then independently authenticated as above.
pub fn discover_verified_cnmt_from_xci_package(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    discover_verified_cnmt_from_xci_package_inner(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        None,
    )
}

/// Pool-aware XCI metadata discovery used by production title loading.
pub fn discover_verified_cnmt_from_xci_package_with_memory_pools(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: &GuestMemoryPools,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    discover_verified_cnmt_from_xci_package_inner(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        Some(memory_pools),
    )
}

fn discover_verified_cnmt_from_xci_package_inner(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<VerifiedCnmt, MetadataNcaDiscoveryError> {
    let inspection = XciReader::parse(source).map_err(MetadataNcaDiscoveryError::Xci)?;
    let mut candidates_scanned = 0usize;
    let mut first_header_error = None;
    let mut selected: Option<VerifiedCnmt> = None;

    for entry in &inspection.secure_entries {
        if !is_canonical_nca_entry_name(&entry.name) {
            continue;
        }
        if candidates_scanned == MAXIMUM_METADATA_NCA_CANDIDATES {
            return Err(MetadataNcaDiscoveryError::TooManyNcaCandidates);
        }
        candidates_scanned += 1;

        let entry_source = inspection
            .content_source(&entry.name)
            .map_err(MetadataNcaDiscoveryError::Xci)?;
        let content_type = match inspect_nca_content_type(&entry_source, prod_keys_contents) {
            Ok(content_type) => content_type,
            Err(error) => {
                if first_header_error.is_none() {
                    first_header_error = Some(error);
                }
                continue;
            }
        };
        if content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        let cnmt = match memory_pools {
            Some(pools) => with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                pools,
                |verified_data, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_with_memory_pools(verified_data, pools)
                },
            ),
            None => with_authenticated_metadata_nca_filesystem_from_package_entry(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                |verified_data, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto(verified_data)
                },
            ),
        }
        .map_err(MetadataNcaDiscoveryError::NcaFilesystem)?
        .map_err(MetadataNcaDiscoveryError::Cnmt)?;

        if selected.is_some() {
            return Err(MetadataNcaDiscoveryError::MultipleAuthenticatedMetadataNcas);
        }
        selected = Some(cnmt);
    }

    if candidates_scanned == 0 {
        return Err(MetadataNcaDiscoveryError::NoNcaCandidates);
    }
    selected.ok_or(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
        candidates_scanned,
        first_header_error,
    })
}

pub fn abi_self_check() -> bool {
    NCA_CONTENT_TYPE_META == 1
        && MAXIMUM_METADATA_NCA_CANDIDATES == 4096
        && MAXIMUM_METADATA_NCA_CANDIDATES <= crate::cnmt_catalog::CATALOG_MAXIMUM_PACKAGE_ENTRIES
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn make_pfs0(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut table = Vec::new();
        let mut payload = Vec::new();

        for (name, bytes) in entries {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);

            table.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            table.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            table.extend_from_slice(&name_offset.to_le_bytes());
            table.extend_from_slice(&0u32.to_le_bytes());

            payload.extend_from_slice(bytes);
        }

        let mut archive = Vec::new();
        archive.extend_from_slice(b"PFS0");
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        archive.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        archive.extend_from_slice(&table);
        archive.extend_from_slice(&strings);
        archive.extend_from_slice(&payload);
        archive
    }

    #[test]
    fn rejects_package_without_canonical_nca_candidates() {
        let bytes = make_pfs0(&[("readme.txt", b"not an NCA")]);
        let source = SliceSource::new(&bytes);
        assert_eq!(
            discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0),
            Err(MetadataNcaDiscoveryError::NoNcaCandidates)
        );
    }

    #[test]
    fn malformed_nca_candidate_never_becomes_verified_metadata() {
        let bytes = make_pfs0(&[(
            "00112233445566778899aabbccddeeff.nca",
            b"not an NCA image",
        )]);
        let source = SliceSource::new(&bytes);
        let result = discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0);
        match result {
            Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
                candidates_scanned,
                first_header_error: Some(_),
            }) => assert_eq!(candidates_scanned, 1),
            other => panic!("unexpected discovery result: {other:?}"),
        }
    }

    #[test]
    fn rejects_noncanonical_uppercase_nca_names_as_candidates() {
        let bytes = make_pfs0(&[(
            "00112233445566778899AABBCCDDEEFF.nca",
            b"not an NCA image",
        )]);
        let source = SliceSource::new(&bytes);
        assert_eq!(
            discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0),
            Err(MetadataNcaDiscoveryError::NoNcaCandidates)
        );
    }

    #[test]
    fn xci_path_rejects_invalid_container_before_candidate_discovery() {
        let source = SliceSource::new(b"not an XCI");
        assert!(matches!(
            discover_verified_cnmt_from_xci_package(&source, b"", None, 0),
            Err(MetadataNcaDiscoveryError::Xci(_))
        ));
    }
}
