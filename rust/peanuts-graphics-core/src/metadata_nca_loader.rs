//! Authenticated metadata-NCA discovery for NSP/PFS0 and XCI secure partitions.
//!
//! Candidate discovery is only a hinting step: the NCA header is decrypted to
//! inspect its content-type byte, but no candidate is trusted on that basis.
//! A selected Meta NCA must then pass production Sign1 verification and the
//! NCA filesystem's hierarchical SHA-256 verification before its unique CNMT
//! entry is accepted after bounded structural and type-specific extended-header
//! validation. A production CNMT may carry the development counterpart's
//! trailing digest; that mismatch is accepted only inside this authenticated path.

use crate::guest_memory_pools::GuestMemoryPools;
use crate::nca_fs_header::NcaFsHeaderError;
use crate::nca_main_header::NcaMainHeaderMetadataFfi;

use crate::{
    cnmt_catalog::{
        is_canonical_metadata_nca_entry_name, is_canonical_nca_entry_name,
    },
    cnmt_title_loader::{
        load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca,
        load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools,
        VerifiedCnmt, VerifiedCnmtLoadError,
    },
    nca_filesystem::{
        inspect_nca_header_metadata, with_authenticated_metadata_nca_filesystem_from_package_entry,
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
pub const CNMT_CONTENT_META_TYPE_APPLICATION: u8 = 0x80;
// Keep the whole launch-failure detail inside DiagnosticUi's 1024-byte log cap.
const MAXIMUM_METADATA_DIAGNOSTIC_BYTES: usize = 900;

fn is_application_cnmt(cnmt: &VerifiedCnmt) -> bool {
    cnmt.summary().content_meta_type == CNMT_CONTENT_META_TYPE_APPLICATION
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MetadataCandidateFailure {
    NcaFilesystem(NcaFilesystemOpenError),
    Cnmt(VerifiedCnmtLoadError),
}

impl From<MetadataCandidateFailure> for MetadataNcaDiscoveryError {
    fn from(value: MetadataCandidateFailure) -> Self {
        match value {
            MetadataCandidateFailure::NcaFilesystem(error) => Self::NcaFilesystem(error),
            MetadataCandidateFailure::Cnmt(error) => Self::Cnmt(error),
        }
    }
}

fn bound_metadata_diagnostic(mut summary: String) -> String {
    if summary.len() <= MAXIMUM_METADATA_DIAGNOSTIC_BYTES {
        return summary;
    }

    // Keep the suffix inside the byte limit and never split a UTF-8 code point.
    let mut end = MAXIMUM_METADATA_DIAGNOSTIC_BYTES - 3;
    while !summary.is_char_boundary(end) {
        end -= 1;
    }
    summary.truncate(end);
    summary.push_str("...");
    summary
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataNcaDiscoveryError {
    Pfs0(Pfs0Error),
    Xci(XciError),
    NoNcaCandidates,
    TooManyNcaCandidates,
    NoAuthenticatedMetadataNca {
        /// Number of parsed package entries in the PFS0 archive or XCI secure partition.
        package_entry_count: usize,
        /// Number of entries whose filename ends in .nca, case-insensitively.
        nca_named_entry_count: usize,
        /// NCA-suffixed entries excluded by the strict canonical lower-case content-ID rule.
        noncanonical_nca_name_count: usize,
        candidates_scanned: usize,
        first_header_error: Option<NcaFilesystemOpenError>,
        /// Decrypted structural header data for successfully parsed candidates.
        /// These summaries are diagnostic only and are not authentication results.
        candidate_headers: Vec<NcaCandidateHeaderSummary>,
    },
    CandidateDiagnosticsAllocationFailed,
    NoApplicationContentMeta {
        package_entry_count: usize,
        nca_named_entry_count: usize,
        noncanonical_nca_name_count: usize,
        candidates_scanned: usize,
        authenticated_metadata_nca_count: usize,
        authenticated_meta_candidates: Vec<AuthenticatedMetaCnmtCandidateSummary>,
    },
    MultipleApplicationContentMetas {
        authenticated_meta_candidates: Vec<AuthenticatedMetaCnmtCandidateSummary>,
    },
    NcaFilesystem(NcaFilesystemOpenError),
    Cnmt(VerifiedCnmtLoadError),
}

/// Compact structural header summary for one canonical NCA package candidate.
/// Values are reported only to diagnose candidate filtering; they do not mark
/// the NCA as authenticated or establish trust in its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NcaCandidateHeaderSummary {
    pub entry_name: String,
    pub format_version: u8,
    pub content_type: u8,
    pub program_id: u64,
    pub proper_key_generation: u8,
    pub has_rights_id: bool,
    pub section_count: u32,
    pub section_header_hashes_verified: usize,
}

/// Outcome of authenticated CNMT classification during package discovery.
/// An ambiguous disposition means multiple independently authenticated
/// Application CNMTs were present, so none was selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthenticatedMetaCnmtDisposition {
    SelectedApplication,
    RejectedNonApplication,
    AmbiguousMultipleApplicationCandidates,
}

/// Non-secret identity of one metadata NCA whose Sign1, section integrity,
/// CNMT digest policy and structural parsing all completed successfully.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedMetaCnmtCandidateSummary {
    pub metadata_nca_entry_name: String,
    pub title_id: u64,
    pub version: u32,
    pub content_meta_type: u8,
    pub disposition: AuthenticatedMetaCnmtDisposition,
}

fn authenticated_meta_cnmt_candidate_summary(
    metadata_nca_entry_name: &str,
    cnmt: &VerifiedCnmt,
    disposition: AuthenticatedMetaCnmtDisposition,
) -> Result<AuthenticatedMetaCnmtCandidateSummary, MetadataNcaDiscoveryError> {
    const MAXIMUM_ENTRY_NAME_BYTES: usize = 96;
    let suffix = if metadata_nca_entry_name.len() > MAXIMUM_ENTRY_NAME_BYTES {
        "..."
    } else {
        ""
    };
    let maximum_prefix = MAXIMUM_ENTRY_NAME_BYTES - suffix.len();
    let mut prefix_len = metadata_nca_entry_name.len().min(maximum_prefix);
    while !metadata_nca_entry_name.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }
    let mut entry_name = String::new();
    entry_name.try_reserve_exact(prefix_len + suffix.len())
        .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
    entry_name.push_str(&metadata_nca_entry_name[..prefix_len]);
    entry_name.push_str(suffix);

    let summary = cnmt.summary();
    Ok(AuthenticatedMetaCnmtCandidateSummary {
        metadata_nca_entry_name: entry_name,
        title_id: summary.title_id,
        version: summary.version,
        content_meta_type: summary.content_meta_type,
        disposition,
    })
}

fn cnmt_content_meta_type_label(content_meta_type: u8) -> &'static str {
    match content_meta_type {
        0x80 => "Application",
        0x81 => "Patch",
        0x82 => "AddOnContent",
        0x83 => "Delta",
        0x84 => "DataPatch",
        _ => "Other",
    }
}

fn append_authenticated_meta_candidates(
    summary: &mut String,
    candidates: &[AuthenticatedMetaCnmtCandidateSummary],
) {
    use std::fmt::Write as _;
    const MAXIMUM_RENDERED_CANDIDATES: usize = 8;
    for (index, candidate) in candidates.iter().take(MAXIMUM_RENDERED_CANDIDATES).enumerate() {
        let disposition = match candidate.disposition {
            AuthenticatedMetaCnmtDisposition::SelectedApplication => "selected",
            AuthenticatedMetaCnmtDisposition::RejectedNonApplication => "rejected-non-application",
            AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates => "ambiguous-multiple-applications",
        };
        let _ = write!(
            summary,
            ";m{}:{}:type={:02x}({}):id={:016x}:v={}:{}",
            index + 1,
            candidate.metadata_nca_entry_name,
            candidate.content_meta_type,
            cnmt_content_meta_type_label(candidate.content_meta_type),
            candidate.title_id,
            candidate.version,
            disposition,
        );
    }
    if candidates.len() > MAXIMUM_RENDERED_CANDIDATES {
        let _ = write!(
            summary,
            ";+{}-authenticated-meta-candidates",
            candidates.len() - MAXIMUM_RENDERED_CANDIDATES,
        );
    }
}

fn candidate_header_summary(
    entry_name: &str,
    metadata: NcaMainHeaderMetadataFfi,
    section_header_hashes_verified: usize,
) -> Result<NcaCandidateHeaderSummary, MetadataNcaDiscoveryError> {
    let mut owned_name = String::new();
    owned_name.try_reserve_exact(entry_name.len())
        .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
    owned_name.push_str(entry_name);
    Ok(NcaCandidateHeaderSummary {
        entry_name: owned_name,
        format_version: metadata.format_version,
        content_type: metadata.content_type,
        program_id: metadata.program_id,
        proper_key_generation: metadata.proper_key_generation,
        has_rights_id: metadata.has_rights_id != 0,
        section_count: metadata.section_count,
        section_header_hashes_verified,
    })
}

fn has_nca_extension(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".nca")
}

/// Metadata discovery accepts ordinary canonical NCA names as well as the
/// standard content-ID `.cnmt.nca` filename. The decrypted header still
/// determines whether an entry is actually a Meta NCA.
fn is_metadata_nca_discovery_candidate_name(name: &str) -> bool {
    is_canonical_nca_entry_name(name) || is_canonical_metadata_nca_entry_name(name)
}

fn nca_content_type_label(content_type: u8) -> &'static str {
    match content_type {
        0 => "Program",
        1 => "Meta",
        2 => "Control",
        3 => "Manual",
        4 => "Data",
        5 => "PublicData",
        _ => "Unknown",
    }
}

impl MetadataNcaDiscoveryError {
    /// Short, bounded-enough diagnostic text for the Android log's 384-byte
    /// per-entry limit. Candidate IDs are abbreviated; the complete names
    /// remain available in the structured error for host-side debugging.
    pub fn diagnostic_summary(&self) -> String {
        let summary = match self {
            Self::NoAuthenticatedMetadataNca {
                package_entry_count,
                nca_named_entry_count,
                noncanonical_nca_name_count,
                candidates_scanned,
                first_header_error,
                candidate_headers,
            } => {
                let header_error = first_header_error.as_ref()
                    .map_or_else(|| "none".to_owned(), |error| format!("{error:?}"));
                let mut summary = format!(
                    "META_NCA_NOT_FOUND:e={package_entry_count}:nca={nca_named_entry_count}:noncanonical={noncanonical_nca_name_count}:scanned={candidates_scanned}:hdr={header_error}"
                );
                for candidate in candidate_headers.iter().take(4) {
                    let content_id_prefix = candidate.entry_name.get(..8).unwrap_or("unknown");
                    use std::fmt::Write as _;
                    let _ = write!(
                        &mut summary,
                        ";{content_id_prefix}:{}:v{}k{}:fs{}/hv{}",
                        nca_content_type_label(candidate.content_type),
                        candidate.format_version,
                        candidate.proper_key_generation,
                        candidate.section_count,
                        candidate.section_header_hashes_verified,
                    );
                }
                if candidate_headers.len() > 4 {
                    use std::fmt::Write as _;
                    let _ = write!(&mut summary, ";+{}", candidate_headers.len() - 4);
                }
                if !candidate_headers.iter().any(|candidate| candidate.content_type == NCA_CONTENT_TYPE_META) {
                    summary.push_str(";NO_META_NCA");
                }
                summary
            }
            Self::NoApplicationContentMeta {
                package_entry_count,
                nca_named_entry_count,
                noncanonical_nca_name_count,
                candidates_scanned,
                authenticated_metadata_nca_count,
                authenticated_meta_candidates,
            } => {
                let mut summary = format!(
                    "APPLICATION_CNMT_NOT_FOUND:e={package_entry_count}:nca={nca_named_entry_count}:noncanonical={noncanonical_nca_name_count}:scanned={candidates_scanned}:authenticated_meta={authenticated_metadata_nca_count}"
                );
                append_authenticated_meta_candidates(&mut summary, authenticated_meta_candidates);
                summary
            }
            Self::MultipleApplicationContentMetas { authenticated_meta_candidates } => {
                let mut summary = format!(
                    "MULTIPLE_APPLICATION_CNMT_CANDIDATES:authenticated_meta={}",
                    authenticated_meta_candidates.len(),
                );
                append_authenticated_meta_candidates(&mut summary, authenticated_meta_candidates);
                summary
            },
            Self::NcaFilesystem(NcaFilesystemOpenError::SectionIntegrityFailure {
                cause: NcaFsHeaderError::IntegrityVerificationFailed {
                    error_code,
                    error_name,
                    blocks_verified,
                    mismatch_block_index,
                    failing_block_offset_bytes,
                    section_start_sector,
                    section_end_sector,
                    section_offset_bytes,
                    data_offset_bytes,
                    data_size_bytes,
                    hash_block_size,
                    hash_region_offset,
                    hash_region_size,
                    data_region_offset,
                    data_region_size,
                    encryption_type,
                },
                filesystem_index,
                key_generation,
                key_generation2,
                proper_key_generation,
                key_index,
                has_rights_id,
                key_source,
                aes_ctr_upper_iv,
            }) => {
                let hash_layer_absolute_offset =
                    section_offset_bytes.saturating_add(*hash_region_offset);
                let hash_layer_counter = hash_layer_absolute_offset / 16;
                format!(
                    "NCA_HASH:E{error_code}:{error_name}:kg={key_generation}/{key_generation2}/{proper_key_generation}:ki={key_index}:rid={}:enc={encryption_type:?}:iv={aes_ctr_upper_iv:016x}:ctr={aes_ctr_upper_iv:016x}{hash_layer_counter:016x}:fs={filesystem_index}:src={key_source}:s={section_start_sector:x}-{section_end_sector:x}@{section_offset_bytes:x}:d={data_offset_bytes:x}+{data_size_bytes:x}:h={hash_region_offset:x}+{hash_region_size:x}:r={data_region_offset:x}+{data_region_size:x}:bs={hash_block_size:x}:v={blocks_verified}:b{}:o{}",
                    if *has_rights_id { 1 } else { 0 },
                    mismatch_block_index.map_or_else(|| "-".to_owned(), |value| format!("{value:x}")),
                    failing_block_offset_bytes.map_or_else(|| "-".to_owned(), |value| format!("{value:x}")),
                )
            },
            Self::Cnmt(VerifiedCnmtLoadError::DigestMismatch {
                metadata_nca_entry_name,
                entry_name,
                entry_size,
                raw_title_id,
                raw_version,
                raw_content_meta_type,
                raw_content_count,
                raw_content_meta_count,
                hashed_bytes,
                calculated_digest,
                stored_digest,
            }) => {
                // Put exact package/metadata filenames and CNMT header identity
                // before the two complete digest values. Canonical NCA/CNMT
                // names fit inside the bounded Android diagnostic.
                use std::fmt::Write as _;
                let nca_name = metadata_nca_entry_name.as_deref().unwrap_or("unknown");
                let mut summary = format!(
                    "CNMT_DIGEST_MISMATCH:nca={nca_name}:cnmt={entry_name}:size={entry_size}:hash={hashed_bytes}:id={raw_title_id:016x}:v={raw_version}:type={raw_content_meta_type:02x}:c={raw_content_count}:m={raw_content_meta_count}:calc="
                );
                for byte in calculated_digest {
                    let _ = write!(&mut summary, "{byte:02x}");
                }
                summary.push_str(":stored=");
                for byte in stored_digest {
                    let _ = write!(&mut summary, "{byte:02x}");
                }
                summary
            }
            Self::NcaFilesystem(NcaFilesystemOpenError::FileSystemHeader(
                NcaFsHeaderError::IntegrityVerificationFailed {
                    error_code,
                    error_name,
                    blocks_verified,
                    mismatch_block_index,
                    failing_block_offset_bytes,
                    section_start_sector,
                    section_end_sector,
                    section_offset_bytes,
                    data_offset_bytes,
                    data_size_bytes,
                    hash_block_size,
                    hash_region_offset,
                    hash_region_size,
                    data_region_offset,
                    data_region_size,
                    encryption_type,
                },
            )) => format!(
                "NCA_FS_INTEGRITY_FAIL:code={error_code}:{error_name}:verified={blocks_verified}:block={}:offset={}:section={section_start_sector}-{section_end_sector}@{section_offset_bytes}:data={data_offset_bytes}+{data_size_bytes}:block_size={hash_block_size}:hash={hash_region_offset}+{hash_region_size}:data_region={data_region_offset}+{data_region_size}:enc={encryption_type:?}",
                mismatch_block_index.map_or_else(|| "none".to_owned(), |value| value.to_string()),
                failing_block_offset_bytes.map_or_else(|| "none".to_owned(), |value| value.to_string()),
            ),
            other => format!("{other:?}"),
        };
        bound_metadata_diagnostic(summary)
    }
}

/// Discover and authenticate the base Application CNMT in an NSP/PFS0 package.
///
/// Merged NSPs may also contain Patch and AddOnContent Meta NCAs. They are
/// authenticated when readable but are not selected by this base-game loader.
///
/// Only canonical lower-case content-ID `.nca` and `.cnmt.nca` names are
/// examined. The filename selects discovery candidates; the decrypted content
/// type byte must still identify a Meta NCA before authentication is attempted.
/// The content type byte is used to avoid RSA work on ordinary NCAs,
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
    let package_entry_count = package.entries().len();
    let mut nca_named_entry_count = 0usize;
    let mut noncanonical_nca_name_count = 0usize;
    let mut candidates_scanned = 0usize;
    let mut first_header_error = None;
    let mut candidate_headers = Vec::new();
    let mut authenticated_metadata_nca_count = 0usize;
    let mut authenticated_meta_candidates = Vec::new();
    let mut first_candidate_failure: Option<MetadataCandidateFailure> = None;
    let mut selected: Option<VerifiedCnmt> = None;

    for entry in package.entries() {
        let has_nca_name = has_nca_extension(&entry.name);
        if has_nca_name {
            nca_named_entry_count += 1;
        }
        if !is_metadata_nca_discovery_candidate_name(&entry.name) {
            if has_nca_name {
                noncanonical_nca_name_count += 1;
            }
            continue;
        }
        if candidates_scanned == MAXIMUM_METADATA_NCA_CANDIDATES {
            return Err(MetadataNcaDiscoveryError::TooManyNcaCandidates);
        }
        candidates_scanned += 1;

        let entry_source = package
            .entry_source(&entry.name)
            .map_err(MetadataNcaDiscoveryError::Pfs0)?;
        let (metadata, section_header_hashes_verified) =
            match inspect_nca_header_metadata(&entry_source, prod_keys_contents) {
                Ok(summary) => summary,
                Err(error) => {
                    if first_header_error.is_none() {
                        first_header_error = Some(error);
                    }
                    continue;
                }
            };
        candidate_headers.try_reserve(1)
            .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
        candidate_headers.push(candidate_header_summary(
            &entry.name,
            metadata,
            section_header_hashes_verified,
        )?);
        if metadata.content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        let candidate_result = match memory_pools {
            Some(pools) => with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                pools,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools(authenticated_meta, pools, &entry.name)
                },
            ),
            None => with_authenticated_metadata_nca_filesystem_from_package_entry(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca(authenticated_meta, &entry.name)
                },
            ),
        };
        let cnmt = match candidate_result {
            Ok(Ok(cnmt)) => cnmt,
            Ok(Err(error)) => {
                if first_candidate_failure.is_none() {
                    first_candidate_failure = Some(MetadataCandidateFailure::Cnmt(error));
                }
                continue;
            }
            Err(error) => {
                if first_candidate_failure.is_none() {
                    first_candidate_failure = Some(MetadataCandidateFailure::NcaFilesystem(error));
                }
                continue;
            }
        };
        authenticated_metadata_nca_count += 1;
        let is_application = is_application_cnmt(&cnmt);
        let disposition = if !is_application {
            AuthenticatedMetaCnmtDisposition::RejectedNonApplication
        } else if selected.is_none() {
            AuthenticatedMetaCnmtDisposition::SelectedApplication
        } else {
            AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates
        };
        authenticated_meta_candidates.try_reserve(1)
            .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
        authenticated_meta_candidates.push(authenticated_meta_cnmt_candidate_summary(
            &entry.name,
            &cnmt,
            disposition,
        )?);

        // An NSP/XCI may contain Application, Patch and AddOnContent Meta NCAs.
        // Retain every authenticated CNMT identity. Only a unique Application
        // CNMT is eligible for this base-game loader.
        if is_application {
            if selected.is_some() {
                for candidate in &mut authenticated_meta_candidates {
                    if candidate.disposition == AuthenticatedMetaCnmtDisposition::SelectedApplication {
                        candidate.disposition =
                            AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates;
                    }
                }
            } else {
                selected = Some(cnmt);
            }
        }
    }

    if candidates_scanned == 0 && nca_named_entry_count == 0 {
        return Err(MetadataNcaDiscoveryError::NoNcaCandidates);
    }
    if authenticated_meta_candidates.iter().any(|candidate| {
        candidate.disposition == AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates
    }) {
        return Err(MetadataNcaDiscoveryError::MultipleApplicationContentMetas {
            authenticated_meta_candidates,
        });
    }
    if let Some(selected) = selected {
        return Ok(selected);
    }
    if let Some(error) = first_candidate_failure {
        return Err(error.into());
    }
    if authenticated_metadata_nca_count != 0 {
        return Err(MetadataNcaDiscoveryError::NoApplicationContentMeta {
            package_entry_count,
            nca_named_entry_count,
            noncanonical_nca_name_count,
            candidates_scanned,
            authenticated_metadata_nca_count,
            authenticated_meta_candidates,
        });
    }
    Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
        package_entry_count,
        nca_named_entry_count,
        noncanonical_nca_name_count,
        candidates_scanned,
        first_header_error,
        candidate_headers,
    })
}

/// Discover and authenticate the base Application CNMT in an XCI secure
/// partition. Patch and AddOnContent CNMTs are not applied by this launcher. XciReader first verifies the card structure, root HFS0 header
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
    let package_entry_count = inspection.secure_entries.len();
    let mut nca_named_entry_count = 0usize;
    let mut noncanonical_nca_name_count = 0usize;
    let mut candidates_scanned = 0usize;
    let mut first_header_error = None;
    let mut candidate_headers = Vec::new();
    let mut authenticated_metadata_nca_count = 0usize;
    let mut authenticated_meta_candidates = Vec::new();
    let mut first_candidate_failure: Option<MetadataCandidateFailure> = None;
    let mut selected: Option<VerifiedCnmt> = None;

    for entry in &inspection.secure_entries {
        let has_nca_name = has_nca_extension(&entry.name);
        if has_nca_name {
            nca_named_entry_count += 1;
        }
        if !is_metadata_nca_discovery_candidate_name(&entry.name) {
            if has_nca_name {
                noncanonical_nca_name_count += 1;
            }
            continue;
        }
        if candidates_scanned == MAXIMUM_METADATA_NCA_CANDIDATES {
            return Err(MetadataNcaDiscoveryError::TooManyNcaCandidates);
        }
        candidates_scanned += 1;

        let entry_source = inspection
            .content_source(&entry.name)
            .map_err(MetadataNcaDiscoveryError::Xci)?;
        let (metadata, section_header_hashes_verified) =
            match inspect_nca_header_metadata(&entry_source, prod_keys_contents) {
                Ok(summary) => summary,
                Err(error) => {
                    if first_header_error.is_none() {
                        first_header_error = Some(error);
                    }
                    continue;
                }
            };
        candidate_headers.try_reserve(1)
            .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
        candidate_headers.push(candidate_header_summary(
            &entry.name,
            metadata,
            section_header_hashes_verified,
        )?);
        if metadata.content_type != NCA_CONTENT_TYPE_META {
            continue;
        }

        let candidate_result = match memory_pools {
            Some(pools) => with_authenticated_metadata_nca_filesystem_from_package_entry_with_memory_pools(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                pools,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools(authenticated_meta, pools, &entry.name)
                },
            ),
            None => with_authenticated_metadata_nca_filesystem_from_package_entry(
                &entry_source,
                prod_keys_contents,
                title_keys_contents,
                filesystem_index,
                |authenticated_meta, _metadata, _filesystem| {
                    load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca(authenticated_meta, &entry.name)
                },
            ),
        };
        let cnmt = match candidate_result {
            Ok(Ok(cnmt)) => cnmt,
            Ok(Err(error)) => {
                if first_candidate_failure.is_none() {
                    first_candidate_failure = Some(MetadataCandidateFailure::Cnmt(error));
                }
                continue;
            }
            Err(error) => {
                if first_candidate_failure.is_none() {
                    first_candidate_failure = Some(MetadataCandidateFailure::NcaFilesystem(error));
                }
                continue;
            }
        };
        authenticated_metadata_nca_count += 1;
        let is_application = is_application_cnmt(&cnmt);
        let disposition = if !is_application {
            AuthenticatedMetaCnmtDisposition::RejectedNonApplication
        } else if selected.is_none() {
            AuthenticatedMetaCnmtDisposition::SelectedApplication
        } else {
            AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates
        };
        authenticated_meta_candidates.try_reserve(1)
            .map_err(|_| MetadataNcaDiscoveryError::CandidateDiagnosticsAllocationFailed)?;
        authenticated_meta_candidates.push(authenticated_meta_cnmt_candidate_summary(
            &entry.name,
            &cnmt,
            disposition,
        )?);

        // An NSP/XCI may contain Application, Patch and AddOnContent Meta NCAs.
        // Retain every authenticated CNMT identity. Only a unique Application
        // CNMT is eligible for this base-game loader.
        if is_application {
            if selected.is_some() {
                for candidate in &mut authenticated_meta_candidates {
                    if candidate.disposition == AuthenticatedMetaCnmtDisposition::SelectedApplication {
                        candidate.disposition =
                            AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates;
                    }
                }
            } else {
                selected = Some(cnmt);
            }
        }
    }

    if candidates_scanned == 0 && nca_named_entry_count == 0 {
        return Err(MetadataNcaDiscoveryError::NoNcaCandidates);
    }
    if authenticated_meta_candidates.iter().any(|candidate| {
        candidate.disposition == AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates
    }) {
        return Err(MetadataNcaDiscoveryError::MultipleApplicationContentMetas {
            authenticated_meta_candidates,
        });
    }
    if let Some(selected) = selected {
        return Ok(selected);
    }
    if let Some(error) = first_candidate_failure {
        return Err(error.into());
    }
    if authenticated_metadata_nca_count != 0 {
        return Err(MetadataNcaDiscoveryError::NoApplicationContentMeta {
            package_entry_count,
            nca_named_entry_count,
            noncanonical_nca_name_count,
            candidates_scanned,
            authenticated_metadata_nca_count,
            authenticated_meta_candidates,
        });
    }
    Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
        package_entry_count,
        nca_named_entry_count,
        noncanonical_nca_name_count,
        candidates_scanned,
        first_header_error,
        candidate_headers,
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

    #[test]
    fn metadata_diagnostic_summary_is_bounded_and_utf8_safe() {
        let long = "é".repeat(MAXIMUM_METADATA_DIAGNOSTIC_BYTES);
        let bounded = bound_metadata_diagnostic(long);
        assert!(bounded.len() <= MAXIMUM_METADATA_DIAGNOSTIC_BYTES);
        assert!(bounded.is_char_boundary(bounded.len()));
        assert!(bounded.ends_with("..."));
    }

    #[test]
    fn cnmt_digest_mismatch_diagnostic_preserves_both_hashes_and_metadata_identity() {
        let filename = "0100abcd12340000.cnmt";
        let error = MetadataNcaDiscoveryError::Cnmt(
            VerifiedCnmtLoadError::DigestMismatch {
                metadata_nca_entry_name: Some("0123456789abcdef0123456789abcdef.cnmt.nca".to_owned()),
                entry_name: filename.to_owned(),
                entry_size: 6_504,
                raw_title_id: 0x0100_abcd_1234_0000,
                raw_version: 42,
                raw_content_meta_type: 0x80,
                raw_content_count: 3,
                raw_content_meta_count: 1,
                hashed_bytes: 6_472,
                calculated_digest: [0x11; 32],
                stored_digest: [0x22; 32],
            },
        );
        let summary = error.diagnostic_summary();
        assert!(summary.len() <= MAXIMUM_METADATA_DIAGNOSTIC_BYTES);
        assert!(summary.contains("0123456789abcdef0123456789abcdef.cnmt.nca"));
        assert!(summary.contains(filename));
        assert!(summary.contains("size=6504"));
        assert!(summary.contains("hash=6472"));
        assert!(summary.contains("id=0100abcd12340000"));
        assert!(summary.contains("v=42"));
        assert!(summary.contains("type=80"));
        assert!(summary.contains("c=3"));
        assert!(summary.contains("m=1"));
        assert!(summary.contains(&format!("calc={}", "11".repeat(32))));
        assert!(summary.contains(&format!("stored={}", "22".repeat(32))));
    }
    use crate::nca_fs_header::NcaEncryptionType;
    // End-to-end test fixture: a synthetic NCA2 Meta file, signed with a
    // test-only key and containing a CNMT whose production-copy trailer keeps
    // the development digest. The NCA section HTree is independently valid.
    const TEST_META_NCA_ENTRY_NAME: &str =
        "0123456789abcdef0123456789abcdef.cnmt.nca";
    const TEST_CNMT_ENTRY_NAME: &str = "0100abcd12340000.cnmt";
    const TEST_TITLE_ID: u64 = 0x0100_abcd_1234_0000;
    const TEST_NCA_HEADER_REGION_SIZE: usize = 0xC00;
    const TEST_NCA_SECTION_OFFSET: usize = 0xC00;
    const TEST_NCA_SECTION_SIZE: usize = 0x5000;
    const TEST_NCA_DATA_REGION_OFFSET: usize = 0x1000;
    const TEST_NCA_DATA_REGION_SIZE: usize = 0x805;
    const TEST_NCA_HASH_REGION_OFFSET: usize = 0x200;
    const TEST_NCA_HASH_BLOCK_SIZE: usize = 0x400;

    fn put_test_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_test_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_test_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn make_inherited_digest_cnmt() -> Vec<u8> {
        const HEADER_SIZE: usize = 0x20;
        const EXTENDED_HEADER_SIZE: usize = 0x10;
        const CONTENT_RECORD_SIZE: usize = 0x38;
        const DIGEST_SIZE: usize = 0x20;
        let mut bytes = vec![
            0u8;
            HEADER_SIZE + EXTENDED_HEADER_SIZE + CONTENT_RECORD_SIZE + DIGEST_SIZE
        ];
        put_test_u16(&mut bytes, 0x0e, EXTENDED_HEADER_SIZE as u16);
        put_test_u64(&mut bytes, 0, TEST_TITLE_ID);
        put_test_u32(&mut bytes, 8, 42);
        bytes[0x0c] = 0x80;
        bytes[0x0d] = 0;
        put_test_u16(&mut bytes, 0x10, 1);
        put_test_u16(&mut bytes, 0x12, 0);
        let record = HEADER_SIZE + EXTENDED_HEADER_SIZE;
        for index in 0..32 {
            bytes[record + index] = (index + 1) as u8;
        }
        for index in 0..16 {
            bytes[record + 0x20 + index] = 0xa0 + index as u8;
        }
        let content_size = 0x01_2345_6789u64;
        for index in 0..5 {
            bytes[record + 0x30 + index] = (content_size >> (index * 8)) as u8;
        }
        bytes[record + 0x35] = 0x5a;
        bytes[record + 0x36] = 1;
        bytes[record + 0x37] = 2;
        let digest_start = bytes.len() - DIGEST_SIZE;
        let digest = crate::sha256::digest(&bytes[..digest_start]);
        bytes[digest_start..].copy_from_slice(&digest);
        // Production CNMT copies may retain the digest from their development
        // counterpart. Keep a structurally valid trailer that is not the hash
        // of the production bytes, without changing the authenticated section.
        bytes[digest_start] ^= 1;
        bytes
    }

    fn make_signed_meta_nca(
        corrupt_sign1: bool,
        corrupt_section_data: bool,
    ) -> (Vec<u8>, String) {
        let cnmt = make_inherited_digest_cnmt();
        let mut data_region = make_pfs0(&[(TEST_CNMT_ENTRY_NAME, &cnmt)]);
        assert!(data_region.len() <= TEST_NCA_DATA_REGION_SIZE);
        data_region.resize(TEST_NCA_DATA_REGION_SIZE, 0);

        let mut section = vec![0u8; TEST_NCA_SECTION_SIZE];
        section[TEST_NCA_DATA_REGION_OFFSET
            ..TEST_NCA_DATA_REGION_OFFSET + TEST_NCA_DATA_REGION_SIZE]
            .copy_from_slice(&data_region);
        for (block_index, offset) in (0..TEST_NCA_DATA_REGION_SIZE)
            .step_by(TEST_NCA_HASH_BLOCK_SIZE)
            .enumerate()
        {
            let amount = (TEST_NCA_DATA_REGION_SIZE - offset).min(TEST_NCA_HASH_BLOCK_SIZE);
            let digest = crate::sha256::digest(&data_region[offset..offset + amount]);
            let hash_start = TEST_NCA_HASH_REGION_OFFSET + block_index * 32;
            section[hash_start..hash_start + 32].copy_from_slice(&digest);
        }

        let mut fs_header = [0u8; 0x200];
        put_test_u16(&mut fs_header, 0, 2);
        fs_header[2] = 1; // PartitionFS
        fs_header[3] = 2; // Hierarchical SHA-256
        fs_header[4] = 1; // No section encryption
        fs_header[5] = 0; // No metadata hash layer
        put_test_u32(&mut fs_header, 0x28, TEST_NCA_HASH_BLOCK_SIZE as u32);
        put_test_u32(&mut fs_header, 0x2c, 2);
        put_test_u64(&mut fs_header, 0x30, TEST_NCA_HASH_REGION_OFFSET as u64);
        put_test_u64(&mut fs_header, 0x38, 0x60);
        put_test_u64(&mut fs_header, 0x40, TEST_NCA_DATA_REGION_OFFSET as u64);
        put_test_u64(&mut fs_header, 0x48, TEST_NCA_DATA_REGION_SIZE as u64);
        let master_hash = crate::sha256::digest(
            &section[TEST_NCA_HASH_REGION_OFFSET..TEST_NCA_HASH_REGION_OFFSET + 0x60],
        );
        fs_header[0x08..0x28].copy_from_slice(&master_hash);

        let nca_size = TEST_NCA_SECTION_OFFSET + TEST_NCA_SECTION_SIZE;
        let mut plaintext_header = [0u8; TEST_NCA_HEADER_REGION_SIZE];
        plaintext_header[..0x100]
            .copy_from_slice(&crate::nca_header_signature::TEST_META_NCA_SIGN1_SIGNATURE);
        if corrupt_sign1 {
            plaintext_header[0] ^= 1;
        }
        plaintext_header[0x200..0x204].copy_from_slice(b"NCA2");
        plaintext_header[0x204] = 0;
        plaintext_header[0x205] = 1; // Meta NCA
        plaintext_header[0x206] = 0;
        plaintext_header[0x207] = 0;
        put_test_u64(&mut plaintext_header, 0x208, nca_size as u64);
        put_test_u64(&mut plaintext_header, 0x210, TEST_TITLE_ID);
        put_test_u32(&mut plaintext_header, 0x218, 0);
        put_test_u32(&mut plaintext_header, 0x21c, 0);
        plaintext_header[0x220] = 0;
        plaintext_header[0x221] = 0;
        put_test_u32(&mut plaintext_header, 0x240, 6);
        put_test_u32(&mut plaintext_header, 0x244, 46);
        plaintext_header[0x280..0x2a0].copy_from_slice(&crate::sha256::digest(&fs_header));
        plaintext_header[0x3fc..0x400].copy_from_slice(b"PMT1");
        plaintext_header[0x400..0x600].copy_from_slice(&fs_header);

        let header_key: [u8; 32] = core::array::from_fn(|index| index as u8);
        let encrypted_header = crate::nca_crypto::encrypt_nca2_header_for_test(
            &plaintext_header,
            &header_key,
        );
        let mut nca = vec![0u8; nca_size];
        nca[..TEST_NCA_HEADER_REGION_SIZE].copy_from_slice(&encrypted_header);
        nca[TEST_NCA_SECTION_OFFSET..].copy_from_slice(&section);
        if corrupt_section_data {
            nca[TEST_NCA_SECTION_OFFSET + TEST_NCA_DATA_REGION_OFFSET + 0x20] ^= 1;
        }

        let mut prod_keys = String::from("header_key = ");
        for byte in header_key {
            use core::fmt::Write as _;
            write!(&mut prod_keys, "{byte:02x}").expect("String writes cannot fail");
        }
        prod_keys.push('\n');
        (nca, prod_keys)
    }

    #[test]
    fn production_meta_nca_discovery_accepts_inherited_digest_only_after_sign1_and_section_verification() {
        let (nca, prod_keys) = make_signed_meta_nca(false, false);
        let package = make_pfs0(&[(TEST_META_NCA_ENTRY_NAME, &nca)]);
        let source = SliceSource::new(&package);
        let cnmt = discover_verified_cnmt_from_pfs0_package(
            &source,
            prod_keys.as_bytes(),
            None,
            0,
        )
        .expect("synthetic production Meta NCA must pass its complete authenticated path");

        assert_eq!(cnmt.summary().title_id, TEST_TITLE_ID);
        assert_eq!(cnmt.summary().content_meta_type, 0x80);
        assert_eq!(cnmt.summary().trailing_digest_verified, 0);
        assert_eq!(cnmt.content_records().len(), 1);
        assert_eq!(
            cnmt.digest_status(),
            crate::cnmt_title_loader::VerifiedCnmtDigestStatus::InheritedDevelopmentDigest,
        );
        assert!(!cnmt.digest_evidence().matches);
        assert_eq!(cnmt.digest_evidence().hashed_bytes, 0x20 + 0x10 + 0x38);
    }

    #[test]
    fn production_meta_nca_discovery_rejects_a_bad_sign1_before_inherited_digest_policy() {
        let (nca, prod_keys) = make_signed_meta_nca(true, false);
        let package = make_pfs0(&[(TEST_META_NCA_ENTRY_NAME, &nca)]);
        let source = SliceSource::new(&package);
        assert!(matches!(
            discover_verified_cnmt_from_pfs0_package(&source, prod_keys.as_bytes(), None, 0),
            Err(MetadataNcaDiscoveryError::NcaFilesystem(
                NcaFilesystemOpenError::HeaderSign1(
                    crate::nca_header_signature::NcaHeaderSign1Error::SignatureMismatch
                )
            ))
        ));
    }

    #[test]
    fn production_meta_nca_discovery_rejects_section_data_outside_the_verified_integrity_tree() {
        let (nca, prod_keys) = make_signed_meta_nca(false, true);
        let package = make_pfs0(&[(TEST_META_NCA_ENTRY_NAME, &nca)]);
        let source = SliceSource::new(&package);
        assert!(matches!(
            discover_verified_cnmt_from_pfs0_package(&source, prod_keys.as_bytes(), None, 0),
            Err(MetadataNcaDiscoveryError::NcaFilesystem(
                NcaFilesystemOpenError::SectionIntegrityFailure { .. }
            ))
        ));
    }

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
    fn application_cnmt_type_is_selected_over_patch_and_dlc_types() {
        use crate::cnmt::CnmtSummaryFfi;
        for (content_meta_type, expected) in [
            (0x80, true),  // Application
            (0x81, false), // Patch
            (0x82, false), // AddOnContent
            (0x83, false), // Delta
        ] {
            let cnmt = VerifiedCnmt::from_parts_for_tests(
                CnmtSummaryFfi { content_meta_type, ..CnmtSummaryFfi::default() },
                Vec::new(),
                Vec::new(),
            );
            assert_eq!(is_application_cnmt(&cnmt), expected);
        }
    }

    #[test]
    fn reports_authenticated_non_application_meta_identity_and_rejection_reason() {
        let error = MetadataNcaDiscoveryError::NoApplicationContentMeta {
            package_entry_count: 3,
            nca_named_entry_count: 3,
            noncanonical_nca_name_count: 0,
            candidates_scanned: 3,
            authenticated_metadata_nca_count: 2,
            authenticated_meta_candidates: vec![
                AuthenticatedMetaCnmtCandidateSummary {
                    metadata_nca_entry_name: "0123456789abcdef0123456789abcdef.cnmt.nca".to_owned(),
                    title_id: 0x0100_abcd_1234_0000,
                    version: 65536,
                    content_meta_type: 0x82,
                    disposition: AuthenticatedMetaCnmtDisposition::RejectedNonApplication,
                },
                AuthenticatedMetaCnmtCandidateSummary {
                    metadata_nca_entry_name: "fedcba9876543210fedcba9876543210.cnmt.nca".to_owned(),
                    title_id: 0x0100_abcd_9999_0000,
                    version: 131072,
                    content_meta_type: 0x81,
                    disposition: AuthenticatedMetaCnmtDisposition::RejectedNonApplication,
                },
            ],
        };
        let summary = error.diagnostic_summary();
        assert!(summary.contains("APPLICATION_CNMT_NOT_FOUND"));
        assert!(summary.contains("authenticated_meta=2"));
        assert!(summary.contains("0123456789abcdef0123456789abcdef.cnmt.nca"));
        assert!(summary.contains("type=82(AddOnContent)"));
        assert!(summary.contains("id=0100abcd12340000"));
        assert!(summary.contains("v=65536"));
        assert!(summary.contains("rejected-non-application"));
        assert!(summary.contains("type=81(Patch)"));
        assert!(summary.contains("id=0100abcd99990000"));
        assert!(summary.len() <= MAXIMUM_METADATA_DIAGNOSTIC_BYTES);
    }

    #[test]
    fn reports_ambiguous_application_candidates_instead_of_selecting_first() {
        let error = MetadataNcaDiscoveryError::MultipleApplicationContentMetas {
            authenticated_meta_candidates: vec![
                AuthenticatedMetaCnmtCandidateSummary {
                    metadata_nca_entry_name: "first.cnmt.nca".to_owned(),
                    title_id: 0x0100_abcd_1234_0000,
                    version: 1,
                    content_meta_type: CNMT_CONTENT_META_TYPE_APPLICATION,
                    disposition: AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates,
                },
                AuthenticatedMetaCnmtCandidateSummary {
                    metadata_nca_entry_name: "second.cnmt.nca".to_owned(),
                    title_id: 0x0100_abcd_1234_0000,
                    version: 2,
                    content_meta_type: CNMT_CONTENT_META_TYPE_APPLICATION,
                    disposition: AuthenticatedMetaCnmtDisposition::AmbiguousMultipleApplicationCandidates,
                },
            ],
        };
        let summary = error.diagnostic_summary();
        assert!(summary.contains("MULTIPLE_APPLICATION_CNMT_CANDIDATES"));
        assert!(summary.contains("first.cnmt.nca"));
        assert!(summary.contains("second.cnmt.nca"));
        assert!(summary.contains("ambiguous-multiple-applications"));
    }

    #[test]
    fn nca_content_type_labels_match_switch_header_values() {
        assert_eq!(nca_content_type_label(0), "Program");
        assert_eq!(nca_content_type_label(1), "Meta");
        assert_eq!(nca_content_type_label(2), "Control");
        assert_eq!(nca_content_type_label(3), "Manual");
        assert_eq!(nca_content_type_label(4), "Data");
        assert_eq!(nca_content_type_label(5), "PublicData");
        assert_eq!(nca_content_type_label(6), "Unknown");
    }

    #[test]
    fn wrong_title_key_integrity_failure_has_bounded_actionable_summary() {
        let error = MetadataNcaDiscoveryError::NcaFilesystem(
            NcaFilesystemOpenError::FileSystemHeader(
                NcaFsHeaderError::IntegrityVerificationFailed {
                    error_code: 19,
                    error_name: "MASTER_HASH_MISMATCH",
                    blocks_verified: 0,
                    mismatch_block_index: Some(u64::MAX),
                    failing_block_offset_bytes: None,
                    section_start_sector: 6,
                    section_end_sector: 46,
                    section_offset_bytes: 0xC00,
                    data_offset_bytes: 0x1C00,
                    data_size_bytes: 0x80000,
                    hash_block_size: 0x4000,
                    hash_region_offset: 0x200,
                    hash_region_size: 0x200,
                    data_region_offset: 0x400,
                    data_region_size: 0x80000,
                    encryption_type: NcaEncryptionType::AesCtr,
                },
            ),
        );

        let summary = error.diagnostic_summary();
        assert!(summary.len() <= 384, "summary exceeds Android log bound: {}", summary.len());
        assert!(summary.contains("MASTER_HASH_MISMATCH"));
        assert!(summary.contains("code=19"));
        assert!(summary.contains("enc=AesCtr"));
        assert!(summary.contains("section=6-46@3072"));
        assert!(summary.contains("offset=none"));
    }

    #[test]
    fn section_integrity_summary_includes_non_secret_ctr_context() {
        let error = MetadataNcaDiscoveryError::NcaFilesystem(
            NcaFilesystemOpenError::SectionIntegrityFailure {
                cause: NcaFsHeaderError::IntegrityVerificationFailed {
                    error_code: 19,
                    error_name: "MASTER_HASH_MISMATCH",
                    blocks_verified: 0,
                    mismatch_block_index: None,
                    failing_block_offset_bytes: None,
                    section_start_sector: 6,
                    section_end_sector: 7,
                    section_offset_bytes: 0xC00,
                    data_offset_bytes: 0xC40,
                    data_size_bytes: 0x190,
                    hash_block_size: 0x1000,
                    hash_region_offset: 0x20,
                    hash_region_size: 0x20,
                    data_region_offset: 0x40,
                    data_region_size: 0x190,
                    encryption_type: NcaEncryptionType::AesCtr,
                },
                filesystem_index: 0,
                key_generation: 0,
                key_generation2: 0,
                proper_key_generation: 0,
                key_index: 0,
                has_rights_id: false,
                key_source: "prod.keys-key-area",
                aes_ctr_upper_iv: 0x1122334455667788,
            },
        );

        let summary = error.diagnostic_summary();
        assert!(summary.len() <= 384, "summary exceeds Android log bound: {}", summary.len());
        assert!(summary.contains("MASTER_HASH_MISMATCH"));
        assert!(summary.contains("src=prod.keys-key-area"));
        assert!(summary.contains("kg=0/0/0"));
        assert!(summary.contains("ki=0:rid=0"));
        assert!(summary.contains("iv=1122334455667788"));
        assert!(summary.contains("ctr=112233445566778800000000000000c2"));
        assert!(summary.contains("s=6-7@c00"));
        assert!(summary.contains("d=c40+190"));
        assert!(!summary.contains("section_key"));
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
                ..
            }) => assert_eq!(candidates_scanned, 1),
            other => panic!("unexpected discovery result: {other:?}"),
        }
    }

    #[test]
    fn reports_but_never_trusts_noncanonical_uppercase_nca_names() {
        let bytes = make_pfs0(&[
            ("readme.txt", b"package metadata"),
            ("00112233445566778899AABBCCDDEEFF.nca", b"not an NCA image"),
        ]);
        let source = SliceSource::new(&bytes);
        match discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0) {
            Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
                package_entry_count,
                nca_named_entry_count,
                noncanonical_nca_name_count,
                candidates_scanned,
                first_header_error,
                candidate_headers,
            }) => {
                assert_eq!(package_entry_count, 2);
                assert_eq!(nca_named_entry_count, 1);
                assert_eq!(noncanonical_nca_name_count, 1);
                assert_eq!(candidates_scanned, 0);
                assert!(first_header_error.is_none());
                assert!(candidate_headers.is_empty());
            }
            other => panic!("unexpected discovery result: {other:?}"),
        }
    }

    #[test]
    fn scans_canonical_cnmt_nca_filename_before_header_authentication() {
        let bytes = make_pfs0(&[(
            "00112233445566778899aabbccddeeff.cnmt.nca",
            b"not an NCA image",
        )]);
        let source = SliceSource::new(&bytes);
        match discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0) {
            Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
                package_entry_count,
                nca_named_entry_count,
                noncanonical_nca_name_count,
                candidates_scanned,
                first_header_error: Some(_),
                candidate_headers,
            }) => {
                assert_eq!(package_entry_count, 1);
                assert_eq!(nca_named_entry_count, 1);
                assert_eq!(noncanonical_nca_name_count, 0);
                assert_eq!(candidates_scanned, 1);
                assert!(candidate_headers.is_empty());
            }
            other => panic!("unexpected discovery result: {other:?}"),
        }
    }

    #[test]
    fn rejects_uppercase_meta_nca_suffix_as_noncanonical() {
        let bytes = make_pfs0(&[(
            "00112233445566778899aabbccddeeff.CNMT.NCA",
            b"not an NCA image",
        )]);
        let source = SliceSource::new(&bytes);
        match discover_verified_cnmt_from_pfs0_package(&source, b"", None, 0) {
            Err(MetadataNcaDiscoveryError::NoAuthenticatedMetadataNca {
                nca_named_entry_count,
                noncanonical_nca_name_count,
                candidates_scanned,
                first_header_error,
                candidate_headers,
                ..
            }) => {
                assert_eq!(nca_named_entry_count, 1);
                assert_eq!(noncanonical_nca_name_count, 1);
                assert_eq!(candidates_scanned, 0);
                assert!(first_header_error.is_none());
                assert!(candidate_headers.is_empty());
            }
            other => panic!("unexpected discovery result: {other:?}"),
        }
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
