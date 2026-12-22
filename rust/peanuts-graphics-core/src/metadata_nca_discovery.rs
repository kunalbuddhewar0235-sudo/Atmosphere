//! Discover and authenticate metadata NCAs in an outer NSP/PFS0 package.
//!
//! A package has no trusted content catalog until its metadata NCA is opened.
//! This module therefore scans candidate NCA entries using the signed NCA
//! header and section-integrity tree, then creates VerifiedCnmt only after the
//! inner CNMT trailing digest and structural parser pass.

use crate::{
    cnmt_title_loader::{load_verified_cnmt_from_nca_pfs0, VerifiedCnmt, VerifiedCnmtLoadError},
    nca_filesystem::{
        with_authenticated_nca_filesystem_from_source,
        with_authenticated_nca_main_header_from_source,
    },
    package::pfs0::{Pfs0Archive, Pfs0Error},
};

pub const MAXIMUM_METADATA_NCA_CANDIDATES: usize = 2048;
pub const NCA_CONTENT_TYPE_META: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataNcaDiscoveryError {
    TooManyNcaCandidates,
    AllocationFailure,
    Package(Pfs0Error),
    Cnmt(VerifiedCnmtLoadError),
    SelectionOutOfRange { requested: usize, available: usize },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredVerifiedCnmt {
    pub metadata_nca_entry_name: String,
    pub cnmt_entry_name: String,
    pub cnmt: VerifiedCnmt,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MetadataNcaDiscoveryReport {
    pub nca_candidates_examined: usize,
    /// NCA Sign1 and section-tree authenticated entries whose NCA header
    /// identifies them as Meta content.
    pub authenticated_metadata_nca_count: usize,
    /// Authenticated Meta NCAs rejected because their inner PFS0/CNMT was
    /// absent, ambiguous, structurally invalid, or digest-invalid.
    pub rejected_metadata_nca_count: usize,
    pub discoveries: Vec<DiscoveredVerifiedCnmt>,
}

fn is_nca_entry_name(name: &str) -> bool {
    name.ends_with(".nca")
}

fn is_cnmt_entry_name(name: &str) -> bool {
    name.ends_with(".cnmt")
}

fn inspect_authenticated_metadata_nca(
    verified_data: &crate::nca_fs_header::NcaVerifiedDataSource<'_>,
    content_type: u8,
    metadata_nca_entry_name: &str,
) -> Result<Option<DiscoveredVerifiedCnmt>, MetadataNcaDiscoveryError> {
    if content_type != NCA_CONTENT_TYPE_META {
        return Ok(None);
    }

    let inner_archive = Pfs0Archive::parse(verified_data)
        .map_err(MetadataNcaDiscoveryError::Package)?;
    let mut cnmt_name: Option<String> = None;
    for entry in inner_archive.entries() {
        if !is_cnmt_entry_name(&entry.name) {
            continue;
        }
        if cnmt_name.is_some() {
            return Err(MetadataNcaDiscoveryError::Package(Pfs0Error::DuplicateName));
        }
        cnmt_name = Some(entry.name.clone());
    }
    let Some(cnmt_entry_name) = cnmt_name else {
        return Err(MetadataNcaDiscoveryError::Package(Pfs0Error::EntryNotFound));
    };

    let cnmt = load_verified_cnmt_from_nca_pfs0(verified_data, &cnmt_entry_name)
        .map_err(MetadataNcaDiscoveryError::Cnmt)?;

    Ok(Some(DiscoveredVerifiedCnmt {
        metadata_nca_entry_name: metadata_nca_entry_name.to_owned(),
        cnmt_entry_name,
        cnmt,
    }))
}

/// Scan an outer PFS0/NSP archive for metadata NCAs. An entry is exposed as a
/// discovery only after NCA Sign1, the selected NCA section integrity tree,
/// CNMT trailing digest, and CNMT structure all pass.
///
/// NCAs that are ordinary program/control/data content or fail their signature
/// or integrity checks are skipped. Authenticated Meta NCAs with invalid inner
/// CNMT metadata are counted as rejected, never returned as verified.
pub fn discover_verified_cnmt_from_pfs0(
    package: &Pfs0Archive<'_>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<MetadataNcaDiscoveryReport, MetadataNcaDiscoveryError> {
    let candidates: Vec<_> = package
        .entries()
        .iter()
        .filter(|entry| is_nca_entry_name(&entry.name))
        .collect();
    if candidates.len() > MAXIMUM_METADATA_NCA_CANDIDATES {
        return Err(MetadataNcaDiscoveryError::TooManyNcaCandidates);
    }

    let mut report = MetadataNcaDiscoveryReport::default();
    report.nca_candidates_examined = candidates.len();
    report
        .discoveries
        .try_reserve_exact(candidates.len())
        .map_err(|_| MetadataNcaDiscoveryError::AllocationFailure)?;

    for candidate in candidates {
        let source = package
            .entry_source(&candidate.name)
            .map_err(MetadataNcaDiscoveryError::Package)?;
        let entry_size = source.len();
        if entry_size == 0 || !source.is_stable() {
            continue;
        }

        // Authenticate the small main header first. This avoids hashing every
        // program/data NCA when only the Meta NCA can contain CNMT.
        let header = with_authenticated_nca_main_header_from_source(
            &source,
            entry_size,
            prod_keys_contents,
            |metadata| metadata,
        );
        let Ok(header_metadata) = header else {
            // Bad Sign1, wrong/missing key, or a changed source: not a candidate.
            continue;
        };
        if header_metadata.content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        report.authenticated_metadata_nca_count =
            report.authenticated_metadata_nca_count.saturating_add(1);

        // The Meta NCA alone pays for full section decryption/integrity checks.
        // The helper re-authenticates Sign1, so the header hint above is never
        // used as an authority for exposing section bytes.
        let attempt = with_authenticated_nca_filesystem_from_source(
            &source,
            entry_size,
            prod_keys_contents,
            title_keys_contents,
            filesystem_index,
            |verified_data, nca_header, _| {
                inspect_authenticated_metadata_nca(
                    verified_data,
                    nca_header.content_type,
                    &candidate.name,
                )
            },
        );

        match attempt {
            Ok(Ok(Some(discovered))) => report.discoveries.push(discovered),
            _ => {
                report.rejected_metadata_nca_count =
                    report.rejected_metadata_nca_count.saturating_add(1);
            }
        }
    }

    report.discoveries.sort_by(|left, right| {
        left.cnmt
            .summary()
            .title_id
            .cmp(&right.cnmt.summary().title_id)
            .then_with(|| {
                left.cnmt
                    .summary()
                    .version
                    .cmp(&right.cnmt.summary().version)
            })
            .then_with(|| {
                left.metadata_nca_entry_name.cmp(&right.metadata_nca_entry_name)
            })
    });

    Ok(report)
}

pub fn abi_self_check() -> bool {
    MAXIMUM_METADATA_NCA_CANDIDATES >= 1024
        && NCA_CONTENT_TYPE_META == 1
        && is_nca_entry_name("00000000000000000000000000000001.nca")
        && !is_nca_entry_name("00000000000000000000000000000001.NCA")
        && is_cnmt_entry_name("0100abcd12340000.cnmt")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{pfs0::Pfs0Archive, SliceSource};

    fn make_pfs0(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let names: Vec<u8> = entries
            .iter()
            .flat_map(|(name, _)| name.as_bytes().iter().copied().chain([0]))
            .collect();
        let table_size = entries.len() * 0x18;
        let data_start = 0x10 + table_size + names.len();
        let data_size: usize = entries.iter().map(|(_, bytes)| bytes.len()).sum();
        let mut result = vec![0u8; data_start + data_size];

        result[0..4].copy_from_slice(b"PFS0");
        result[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        result[8..12].copy_from_slice(&(names.len() as u32).to_le_bytes());

        let mut names_offset = 0usize;
        let mut data_offset = 0usize;
        for (index, (name, bytes)) in entries.iter().enumerate() {
            let record = 0x10 + index * 0x18;
            result[record..record + 8].copy_from_slice(&(data_offset as u64).to_le_bytes());
            result[record + 8..record + 16]
                .copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            result[record + 16..record + 20]
                .copy_from_slice(&(names_offset as u32).to_le_bytes());
            names_offset += name.len() + 1;
            data_offset += bytes.len();
        }

        let names_start = 0x10 + table_size;
        result[names_start..names_start + names.len()].copy_from_slice(&names);
        let mut output_offset = data_start;
        for (_, bytes) in entries {
            result[output_offset..output_offset + bytes.len()].copy_from_slice(bytes);
            output_offset += bytes.len();
        }
        result
    }

    #[test]
    fn scans_only_lowercase_nca_entries_from_outer_package() {
        let bytes = make_pfs0(&[
            ("program.nca", b"NCA0"),
            ("meta.NCA", b"NCA1"),
            ("control.nca", b"NCA2"),
            ("readme.txt", b"data"),
        ]);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        assert_eq!(
            archive
                .entries()
                .iter()
                .filter(|entry| is_nca_entry_name(&entry.name))
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["program.nca", "control.nca"]
        );
    }

    #[test]
    fn detects_cnmt_entries_without_confusing_other_metadata_files() {
        assert!(is_cnmt_entry_name("0100abcd12340000.cnmt"));
        assert!(!is_cnmt_entry_name("main.npdm"));
        assert!(!is_cnmt_entry_name("main"));
    }

    #[test]
    fn rejects_candidate_overflow_before_attempting_nca_reads() {
        let names: Vec<String> = (0..=MAXIMUM_METADATA_NCA_CANDIDATES)
            .map(|index| format!("{index:032x}.nca"))
            .collect();
        let owned: Vec<(&str, &[u8])> = names
            .iter()
            .map(|name| (name.as_str(), b"x".as_slice()))
            .collect();
        let bytes = make_pfs0(&owned);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        assert_eq!(
            discover_verified_cnmt_from_pfs0(&archive, &[], None, 0),
            Err(MetadataNcaDiscoveryError::TooManyNcaCandidates)
        );
    }

    #[test]
    fn reports_empty_discovery_without_promoting_unverified_entries() {
        let bytes = make_pfs0(&[("program.nca", b"not-an-nca")]);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        let report = discover_verified_cnmt_from_pfs0(&archive, &[], None, 0).unwrap();
        assert_eq!(report.nca_candidates_examined, 1);
        assert!(report.discoveries.is_empty());
        assert_eq!(report.authenticated_metadata_nca_count, 0);
    }

    #[test]
    fn reports_stable_discovery_abi_contract() {
        assert!(abi_self_check());
    }
}
