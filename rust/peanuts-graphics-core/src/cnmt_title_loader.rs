//! Integrity-verified CNMT loading from an NCA-contained PFS0 archive.
//!
//! This path accepts only an NCA data source whose section integrity has
//! already been verified. It then bounds and reads the selected CNMT entry,
//! applies the caller's digest policy, validates the CNMT type-specific
//! extended header, and only then exposes fully owned Rust metadata.

use std::sync::Arc;

use crate::{
    cnmt::{
        parse_cnmt, parsed_cnmt_memory_reservation_bytes, CnmtContentMetaRecordFfi,
        CnmtContentRecordFfi, CnmtSummaryFfi, ParsedCnmt, CNMT_MAXIMUM_FILE_SIZE,
    },
    cnmt_digest::{inspect_cnmt_digest, CnmtDigestReport},
    cnmt_extended_header::{
        parse_cnmt_extended_header, CnmtExtendedHeaderInputFfi,
        CnmtExtendedMetadataSummaryFfi,
    },
    nca_filesystem::AuthenticatedProductionMetaNcaData,
    nca_fs_header::NcaVerifiedDataSource,
    package::{
        pfs0::{Pfs0Archive, Pfs0Error},
        ReadAt, SourceReadError,
    },
    guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifiedCnmtDigestStatus {
    LocallyVerified,
    InheritedDevelopmentDigest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CnmtDigestPolicy {
    RequireMatch,
    AllowInheritedDevelopmentDigest,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VerifiedCnmtLoadError {
    Pfs0(Pfs0Error),
    NoCnmtEntry,
    MultipleCnmtEntries,
    EntryTooLarge,
    AllocationFailure,
    MemoryPool(GuestMemoryPoolError),
    SourceChanged,
    SourceRead(SourceReadError),
    Digest(i32),
    DigestMismatch {
        metadata_nca_entry_name: Option<String>,
        entry_name: String,
        entry_size: u64,
        raw_title_id: u64,
        raw_version: u32,
        raw_content_meta_type: u8,
        raw_content_count: u16,
        raw_content_meta_count: u16,
        hashed_bytes: usize,
        calculated_digest: [u8; 32],
        stored_digest: [u8; 32],
    },
    Parse(i32),
    ExtendedHeader(i32),
}

/// CNMT data exposed only after the containing NCA section is authenticated
/// and its digest policy is satisfied: a local digest match for strict callers,
/// or an inherited development digest for the production-authenticated path.
/// It is intentionally not `Clone`: cloning the owned record vectors would
/// duplicate heap use while sharing only one pool reservation. Share it with
/// `Arc<VerifiedCnmt>` when multiple owners need the same verified metadata.
#[derive(Debug)]
pub struct VerifiedCnmt {
    summary: CnmtSummaryFfi,
    content_records: Vec<CnmtContentRecordFfi>,
    content_meta_records: Vec<CnmtContentMetaRecordFfi>,
    digest_status: VerifiedCnmtDigestStatus,
    digest_evidence: CnmtDigestReport,
    extended_metadata: CnmtExtendedMetadataSummaryFfi,
    /// Retained parsed-CNMT heap footprint charged to System-core while this
    /// verified metadata object is live during authenticated title creation.
    _memory_reservation: Option<Arc<PoolReservation>>,
}

impl PartialEq for VerifiedCnmt {
    fn eq(&self, other: &Self) -> bool {
        self.summary == other.summary
            && self.content_records == other.content_records
            && self.content_meta_records == other.content_meta_records
            && self.digest_status == other.digest_status
            && self.digest_evidence == other.digest_evidence
            && self.extended_metadata == other.extended_metadata
    }
}

impl Eq for VerifiedCnmt {}

impl VerifiedCnmt {
    pub fn summary(&self) -> &CnmtSummaryFfi {
        &self.summary
    }

    pub fn content_records(&self) -> &[CnmtContentRecordFfi] {
        &self.content_records
    }

    pub fn content_meta_records(&self) -> &[CnmtContentMetaRecordFfi] {
        &self.content_meta_records
    }

    pub fn digest_status(&self) -> VerifiedCnmtDigestStatus {
        self.digest_status
    }

    pub fn digest_evidence(&self) -> &CnmtDigestReport {
        &self.digest_evidence
    }

    pub fn extended_metadata(&self) -> &CnmtExtendedMetadataSummaryFfi {
        &self.extended_metadata
    }

    /// Synthetic construction is available only to this crate's unit tests.
    /// Production callers can obtain this type only from the verified loader.
    #[cfg(test)]
    pub(crate) fn from_parts_for_tests(
        summary: CnmtSummaryFfi,
        content_records: Vec<CnmtContentRecordFfi>,
        content_meta_records: Vec<CnmtContentMetaRecordFfi>,
    ) -> Self {
        Self::from_parts_for_tests_with_digest_status(
            summary,
            content_records,
            content_meta_records,
            VerifiedCnmtDigestStatus::LocallyVerified,
        )
    }

    #[cfg(test)]
    pub(crate) fn from_parts_for_tests_with_digest_status(
        summary: CnmtSummaryFfi,
        content_records: Vec<CnmtContentRecordFfi>,
        content_meta_records: Vec<CnmtContentMetaRecordFfi>,
        digest_status: VerifiedCnmtDigestStatus,
    ) -> Self {
        Self {
            summary,
            content_records,
            content_meta_records,
            digest_status,
            digest_evidence: CnmtDigestReport {
                hashed_bytes: 0,
                calculated_digest: [0; 32],
                stored_digest: [0; 32],
                matches: digest_status == VerifiedCnmtDigestStatus::LocallyVerified,
            },
            extended_metadata: CnmtExtendedMetadataSummaryFfi::default(),
            _memory_reservation: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_parts_for_tests_with_extended_metadata(
        summary: CnmtSummaryFfi,
        content_records: Vec<CnmtContentRecordFfi>,
        extended_metadata: CnmtExtendedMetadataSummaryFfi,
    ) -> Self {
        let mut value = Self::from_parts_for_tests(summary, content_records, Vec::new());
        value.extended_metadata = extended_metadata;
        value
    }
}

impl From<Pfs0Error> for VerifiedCnmtLoadError {
    fn from(value: Pfs0Error) -> Self {
        match value {
            Pfs0Error::MemoryPool(error) => Self::MemoryPool(error),
            other => Self::Pfs0(other),
        }
    }
}

/// Resolve and load a named CNMT entry from an internally verified NCA PFS0
/// data view. The entry is capped at the parser's 16 MiB maximum, copied with
/// fallible allocation, read through a bounded stable source, digest-verified,
/// and structurally parsed. No C ABI or native bridge is used.
pub fn load_verified_cnmt_from_nca_pfs0(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_inner(
        verified_data, entry_name, None, CnmtDigestPolicy::RequireMatch,
    )
}

pub fn load_verified_cnmt_from_nca_pfs0_with_memory_pools(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory_pools: &GuestMemoryPools,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_inner(
        verified_data, entry_name, Some(memory_pools), CnmtDigestPolicy::RequireMatch,
    )
}

fn load_verified_cnmt_from_nca_pfs0_inner(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory_pools: Option<&GuestMemoryPools>,
    digest_policy: CnmtDigestPolicy,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    let pfs0 = match memory_pools {
        Some(pools) => Pfs0Archive::parse_with_memory_pools(verified_data, pools),
        None => Pfs0Archive::parse(verified_data),
    }?;
    load_verified_cnmt_from_pfs0_archive(&pfs0, entry_name, memory_pools, digest_policy, None)
}

/// Discover the unique CNMT file in a section-integrity-verified metadata-NCA
/// PFS0 view. Retail metadata NCAs commonly name the CNMT after their title ID;
/// callers must not assume a fixed `meta.cnmt` filename.
pub fn load_verified_cnmt_from_nca_pfs0_auto(
    verified_data: &NcaVerifiedDataSource<'_>,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_auto_inner(
        verified_data, None, CnmtDigestPolicy::RequireMatch, None,
    )
}

pub fn load_verified_cnmt_from_nca_pfs0_auto_with_memory_pools(
    verified_data: &NcaVerifiedDataSource<'_>,
    memory_pools: &GuestMemoryPools,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_auto_inner(
        verified_data, Some(memory_pools), CnmtDigestPolicy::RequireMatch, None,
    )
}

/// Production metadata-NCA discovery may accept the development digest
/// inherited by its production CNMT counterpart. These crate-private entry
/// points are only used inside the production Meta-NCA opener's closure, after
/// NCA Sign1 and the selected section's Hierarchical-SHA256 tree have passed.
pub(crate) fn load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca(
    authenticated_meta: &AuthenticatedProductionMetaNcaData<'_, '_>,
    metadata_nca_entry_name: &str,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_auto_inner(
        authenticated_meta.verified_data(), None, CnmtDigestPolicy::AllowInheritedDevelopmentDigest,
        Some(metadata_nca_entry_name),
    )
}

pub(crate) fn load_verified_cnmt_from_nca_pfs0_auto_from_authenticated_production_meta_nca_with_memory_pools(
    authenticated_meta: &AuthenticatedProductionMetaNcaData<'_, '_>,
    memory_pools: &GuestMemoryPools,
    metadata_nca_entry_name: &str,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    load_verified_cnmt_from_nca_pfs0_auto_inner(
        authenticated_meta.verified_data(),
        Some(memory_pools),
        CnmtDigestPolicy::AllowInheritedDevelopmentDigest,
        Some(metadata_nca_entry_name),
    )
}

fn load_verified_cnmt_from_nca_pfs0_auto_inner(
    verified_data: &NcaVerifiedDataSource<'_>,
    memory_pools: Option<&GuestMemoryPools>,
    digest_policy: CnmtDigestPolicy,
    metadata_nca_entry_name: Option<&str>,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    let pfs0 = match memory_pools {
        Some(pools) => Pfs0Archive::parse_with_memory_pools(verified_data, pools),
        None => Pfs0Archive::parse(verified_data),
    }?;
    let mut selected: Option<&str> = None;

    for entry in pfs0.entries() {
        if entry.name.ends_with(".cnmt") {
            if selected.is_some() {
                return Err(VerifiedCnmtLoadError::MultipleCnmtEntries);
            }
            selected = Some(entry.name.as_str());
        }
    }

    let entry_name = selected.ok_or(VerifiedCnmtLoadError::NoCnmtEntry)?;
    load_verified_cnmt_from_pfs0_archive(
        &pfs0, entry_name, memory_pools, digest_policy, metadata_nca_entry_name,
    )
}

fn load_verified_cnmt_from_pfs0_archive(
    pfs0: &Pfs0Archive<'_>,
    entry_name: &str,
    memory_pools: Option<&GuestMemoryPools>,
    digest_policy: CnmtDigestPolicy,
    metadata_nca_entry_name: Option<&str>,
) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
    let entry = pfs0.entry_source(entry_name)?;

    if !entry.is_stable() {
        return Err(VerifiedCnmtLoadError::SourceChanged);
    }
    let entry_len = entry.len();
    if entry_len > CNMT_MAXIMUM_FILE_SIZE as u64 {
        return Err(VerifiedCnmtLoadError::EntryTooLarge);
    }
    let allocation_len =
        usize::try_from(entry_len).map_err(|_| VerifiedCnmtLoadError::EntryTooLarge)?;

    let _input_reservation = memory_pools
        .map(|pools| pools.reserve_system_temporary(entry_len.max(1)))
        .transpose()
        .map_err(VerifiedCnmtLoadError::MemoryPool)?;

    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(allocation_len)
        .map_err(|_| VerifiedCnmtLoadError::AllocationFailure)?;
    bytes.resize(allocation_len, 0);

    entry
        .read_exact_at(0, &mut bytes, entry_len)
        .map_err(VerifiedCnmtLoadError::SourceRead)?;
    if !entry.is_stable() {
        return Err(VerifiedCnmtLoadError::SourceChanged);
    }

    let digest_evidence =
        inspect_cnmt_digest(&bytes).map_err(VerifiedCnmtLoadError::Digest)?;
    let digest_status = if digest_evidence.matches {
        VerifiedCnmtDigestStatus::LocallyVerified
    } else if digest_policy == CnmtDigestPolicy::AllowInheritedDevelopmentDigest {
        // Production CNMT files can retain the digest from their development
        // counterpart. This policy is only reachable from the authenticated
        // production Meta-NCA discovery path above. The mismatch is retained
        // as evidence and is not mislabeled as a locally verified digest.
        VerifiedCnmtDigestStatus::InheritedDevelopmentDigest
    } else {
        return Err(VerifiedCnmtLoadError::DigestMismatch {
            metadata_nca_entry_name: metadata_nca_entry_name
                .map(try_copy_diagnostic_name)
                .transpose()?,
            entry_name: try_copy_diagnostic_name(entry_name)?,
            entry_size: entry_len,
            raw_title_id: u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3],
                bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            raw_version: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            raw_content_meta_type: bytes[0x0c],
            raw_content_count: u16::from_le_bytes([bytes[0x10], bytes[0x11]]),
            raw_content_meta_count: u16::from_le_bytes([bytes[0x12], bytes[0x13]]),
            hashed_bytes: digest_evidence.hashed_bytes,
            calculated_digest: digest_evidence.calculated_digest,
            stored_digest: digest_evidence.stored_digest,
        });
    };
    // Admit the parsed record vectors before parse_cnmt performs either
    // try_reserve_exact allocation. Keep this lease with VerifiedCnmt.
    let retained_bytes = parsed_cnmt_memory_reservation_bytes(&bytes)
        .map_err(VerifiedCnmtLoadError::Parse)?;
    let memory_reservation = memory_pools
        .map(|pools| pools.reserve_system_temporary(retained_bytes.max(1)))
        .transpose()
        .map_err(VerifiedCnmtLoadError::MemoryPool)?
        .map(Arc::new);

    let mut parsed: ParsedCnmt = parse_cnmt(&bytes).map_err(VerifiedCnmtLoadError::Parse)?;
    let extended_input = CnmtExtendedHeaderInputFfi {
        content_meta_type: parsed.summary.content_meta_type,
        reserved: 0,
        extended_header_size: parsed.summary.extended_header_size,
        content_count: parsed.summary.content_count,
        content_meta_count: parsed.summary.content_meta_count,
        opaque_extended_data_bytes: parsed.summary.opaque_extended_data_bytes,
    };
    let extended_metadata = parse_cnmt_extended_header(&bytes, &extended_input)
        .map_err(VerifiedCnmtLoadError::ExtendedHeader)?;
    parsed.summary.trailing_digest_verified =
        u8::from(digest_status == VerifiedCnmtDigestStatus::LocallyVerified);
    drop(bytes);
    drop(_input_reservation);

    Ok(VerifiedCnmt {
        summary: parsed.summary,
        content_records: parsed.content_records,
        content_meta_records: parsed.content_meta_records,
        digest_status,
        digest_evidence,
        extended_metadata,
        _memory_reservation: memory_reservation,
    })
}

const MAX_DIAGNOSTIC_ENTRY_NAME_BYTES: usize = 96;

fn try_copy_diagnostic_name(name: &str) -> Result<String, VerifiedCnmtLoadError> {
    let suffix = if name.len() > MAX_DIAGNOSTIC_ENTRY_NAME_BYTES {
        "..."
    } else {
        ""
    };
    let maximum_prefix = MAX_DIAGNOSTIC_ENTRY_NAME_BYTES - suffix.len();
    let mut prefix_len = name.len().min(maximum_prefix);
    while !name.is_char_boundary(prefix_len) {
        prefix_len -= 1;
    }

    let mut copy = String::new();
    copy.try_reserve_exact(prefix_len + suffix.len())
        .map_err(|_| VerifiedCnmtLoadError::AllocationFailure)?;
    copy.push_str(&name[..prefix_len]);
    copy.push_str(suffix);
    Ok(copy)
}

/// Fixed integration contract check for the verified NCA → PFS0 → CNMT path.
pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cnmt::{
            CNMT_CONTENT_RECORD_SIZE, CNMT_DIGEST_SIZE, CNMT_HEADER_SIZE,
            CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS,
        },
        cnmt_extended_header::HEADER_SIZE_MISMATCH,
        nca_fs_header::{
            verify_nca_section_and_open_pfs0, NCA_FS_HEADER_SIZE, NCA_SECTOR_SIZE,
            ENCRYPTION_NONE, HASH_TYPE_HIERARCHICAL_SHA256, NcaFsType,
            NcaMetadataHashType, SUPPORTED_FS_HEADER_VERSION,
        },
        nca_section_integrity::NcaFileSystemInfoFfi,
        package::SliceSource,
        sha256,
    };

    const SECTION_OFFSET: usize = 0xC00;
    const SECTION_SIZE: usize = 0x5000;
    const DATA_REGION_OFFSET: usize = 0x1000;
    const DATA_REGION_SIZE: usize = 0x805;
    const HASH_REGION_OFFSET: usize = 0x200;
    const HASH_BLOCK_SIZE: usize = 0x400;
    const CNMT_ENTRY_NAME: &str = "meta.cnmt";

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn make_cnmt() -> Vec<u8> {
        const APPLICATION_EXTENDED_HEADER_SIZE: usize = 0x10;
        let mut bytes = vec![
            0u8;
            CNMT_HEADER_SIZE
                + APPLICATION_EXTENDED_HEADER_SIZE
                + CNMT_CONTENT_RECORD_SIZE
                + CNMT_DIGEST_SIZE
        ];
        put16(&mut bytes, 0x0e, APPLICATION_EXTENDED_HEADER_SIZE as u16);
        put64(&mut bytes, 0, 0x0100_abcd_1234_0000);
        put32(&mut bytes, 8, 42);
        bytes[0x0c] = 0x80;
        bytes[0x0d] = 0;
        put16(&mut bytes, 0x10, 1);
        put16(&mut bytes, 0x12, 0);

        let record = CNMT_HEADER_SIZE + APPLICATION_EXTENDED_HEADER_SIZE;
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

        let digest_start = bytes.len() - CNMT_DIGEST_SIZE;
        let digest = sha256::digest(&bytes[..digest_start]);
        bytes[digest_start..].copy_from_slice(&digest);
        bytes
    }

    fn reseal_cnmt_digest(bytes: &mut [u8]) {
        let digest_start = bytes.len() - CNMT_DIGEST_SIZE;
        let digest = sha256::digest(&bytes[..digest_start]);
        bytes[digest_start..].copy_from_slice(&digest);
    }

    fn make_pfs0_data_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = vec![0u8; DATA_REGION_SIZE];
        data[..4].copy_from_slice(b"PFS0");
        let mut strings = Vec::new();
        let mut cursor = 0u64;

        put32(&mut data, 4, entries.len() as u32);
        for (index, (entry_name, bytes)) in entries.iter().enumerate() {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(entry_name.as_bytes());
            strings.push(0);

            let record = 0x10 + index * 0x18;
            put64(&mut data, record, cursor);
            put64(&mut data, record + 8, bytes.len() as u64);
            put32(&mut data, record + 16, name_offset);
            cursor = cursor.checked_add(bytes.len() as u64).unwrap();
        }

        put32(&mut data, 8, strings.len() as u32);
        let string_offset = 0x10 + entries.len() * 0x18;
        let payload_offset = string_offset + strings.len();
        data[string_offset..payload_offset].copy_from_slice(&strings);

        let mut payload_cursor = payload_offset;
        for (_, bytes) in entries {
            data[payload_cursor..payload_cursor + bytes.len()].copy_from_slice(bytes);
            payload_cursor += bytes.len();
        }
        data
    }

    fn update_integrity_hashes(
        fs_header: &mut [u8; NCA_FS_HEADER_SIZE],
        storage: &mut [u8],
        data_start: usize,
    ) {
        let mut block_count = 0usize;
        for offset in (0..DATA_REGION_SIZE).step_by(HASH_BLOCK_SIZE) {
            let amount = core::cmp::min(HASH_BLOCK_SIZE, DATA_REGION_SIZE - offset);
            let digest = sha256::digest(&storage[data_start + offset..data_start + offset + amount]);
            let hash_start = SECTION_OFFSET + HASH_REGION_OFFSET + block_count * 32;
            storage[hash_start..hash_start + 32].copy_from_slice(&digest);
            block_count += 1;
        }

        let hash_size = block_count * 32;
        let hash_start = SECTION_OFFSET + HASH_REGION_OFFSET;
        let master = sha256::digest(&storage[hash_start..hash_start + hash_size]);
        fs_header[0x08..0x28].copy_from_slice(&master);
    }

    fn make_verified_nca_fixture(
        cnmt: &[u8],
    ) -> ([u8; NCA_FS_HEADER_SIZE], Vec<u8>, NcaFileSystemInfoFfi) {
        make_verified_nca_fixture_named(cnmt, CNMT_ENTRY_NAME)
    }

    fn make_verified_nca_fixture_named(
        cnmt: &[u8],
        entry_name: &str,
    ) -> ([u8; NCA_FS_HEADER_SIZE], Vec<u8>, NcaFileSystemInfoFfi) {
        make_verified_nca_fixture_entries(&[(entry_name, cnmt)])
    }

    fn make_verified_nca_fixture_entries(
        entries: &[(&str, &[u8])],
    ) -> ([u8; NCA_FS_HEADER_SIZE], Vec<u8>, NcaFileSystemInfoFfi) {
        let mut fs_header = [0u8; NCA_FS_HEADER_SIZE];
        put16(&mut fs_header, 0, SUPPORTED_FS_HEADER_VERSION);
        fs_header[2] = NcaFsType::PartitionFs as u8;
        fs_header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        fs_header[4] = ENCRYPTION_NONE;
        fs_header[5] = NcaMetadataHashType::None as u8;
        put32(&mut fs_header, 0x28, HASH_BLOCK_SIZE as u32);
        put32(&mut fs_header, 0x2c, 2);
        put64(&mut fs_header, 0x30, HASH_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x38, 0x60);
        put64(&mut fs_header, 0x40, DATA_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x48, DATA_REGION_SIZE as u64);

        let mut storage = vec![0u8; SECTION_OFFSET + SECTION_SIZE];
        let pfs0 = make_pfs0_data_entries(entries);
        let data_start = SECTION_OFFSET + DATA_REGION_OFFSET;
        storage[data_start..data_start + DATA_REGION_SIZE].copy_from_slice(&pfs0);
        update_integrity_hashes(&mut fs_header, &mut storage, data_start);

        let info = NcaFileSystemInfoFfi {
            start_sector: (SECTION_OFFSET / NCA_SECTOR_SIZE as usize) as u32,
            end_sector: ((SECTION_OFFSET + SECTION_SIZE) / NCA_SECTOR_SIZE as usize) as u32,
            hash_sectors: 0,
            reserved: 0,
        };
        (fs_header, storage, info)
    }

    fn load_fixture_with_policy(
        cnmt: &[u8],
        entry_name: &str,
        digest_policy: CnmtDigestPolicy,
    ) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
        let (fs_header, storage, info) = make_verified_nca_fixture(cnmt);
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        )
        .unwrap();
        let pfs0 = Pfs0Archive::parse(&verified).unwrap();
        load_verified_cnmt_from_pfs0_archive(&pfs0, entry_name, None, digest_policy, None)
    }

    fn load_fixture(
        cnmt: &[u8],
        entry_name: &str,
    ) -> Result<VerifiedCnmt, VerifiedCnmtLoadError> {
        load_fixture_with_policy(cnmt, entry_name, CnmtDigestPolicy::RequireMatch)
    }

    #[test]
    fn loads_cnmt_only_after_outer_and_inner_integrity_verification() {
        let cnmt = make_cnmt();
        let parsed = load_fixture(&cnmt, CNMT_ENTRY_NAME).unwrap();

        assert_eq!(parsed.summary.title_id, 0x0100_abcd_1234_0000);
        assert_eq!(parsed.summary.version, 42);
        assert_eq!(parsed.summary.trailing_digest_present, 1);
        assert_eq!(parsed.summary.trailing_digest_verified, 1);
        assert_eq!(parsed.digest_status(), VerifiedCnmtDigestStatus::LocallyVerified);
        assert_eq!(parsed.extended_metadata().extended_header_validated, 1);
        assert_eq!(parsed.summary.content_count, 1);
        assert_eq!(parsed.content_records.len(), 1);
        assert_eq!(parsed.content_records[0].content_id[0], 0xa0);
        assert_eq!(parsed.content_records[0].content_id[15], 0xaf);
        assert_eq!(parsed.content_records[0].size, 0x01_2345_6789);
        assert_eq!(parsed.content_meta_records.len(), 0);
    }

    #[test]
    fn diagnostic_entry_name_copy_is_bounded_and_utf8_safe() {
        let name = "é".repeat(4096);
        let copied = try_copy_diagnostic_name(&name).unwrap();
        assert!(copied.len() <= MAX_DIAGNOSTIC_ENTRY_NAME_BYTES);
        assert!(copied.is_char_boundary(copied.len()));
        assert!(copied.ends_with("..."));
        assert_eq!(try_copy_diagnostic_name("title.cnmt").unwrap(), "title.cnmt");
    }

    #[test]
    fn rejects_cnmt_digest_mismatch_inside_valid_nca_section() {
        let mut cnmt = make_cnmt();
        *cnmt.last_mut().unwrap() ^= 0x80;

        assert!(matches!(
            load_fixture(&cnmt, CNMT_ENTRY_NAME),
            Err(VerifiedCnmtLoadError::DigestMismatch { .. })
        ));
    }

    #[test]
    fn accepts_inherited_digest_only_with_production_metadata_policy() {
        let mut cnmt = make_cnmt();
        *cnmt.last_mut().unwrap() ^= 0x80;

        let parsed = load_fixture_with_policy(
            &cnmt,
            CNMT_ENTRY_NAME,
            CnmtDigestPolicy::AllowInheritedDevelopmentDigest,
        ).unwrap();

        assert_eq!(
            parsed.digest_status(),
            VerifiedCnmtDigestStatus::InheritedDevelopmentDigest,
        );
        assert!(!parsed.digest_evidence().matches);
        assert_eq!(parsed.digest_evidence().hashed_bytes, cnmt.len() - CNMT_DIGEST_SIZE);
        assert_eq!(parsed.summary.trailing_digest_verified, 0);
        assert_eq!(parsed.extended_metadata().extended_header_validated, 1);
    }

    #[test]
    fn rejects_inherited_digest_mismatch_in_strict_loader() {
        let mut cnmt = make_cnmt();
        *cnmt.last_mut().unwrap() ^= 0x80;

        assert!(matches!(
            load_fixture(&cnmt, CNMT_ENTRY_NAME),
            Err(VerifiedCnmtLoadError::DigestMismatch { .. })
        ));
    }

    #[test]
    fn rejects_malformed_cnmt_even_when_its_digest_is_valid() {
        let mut cnmt = make_cnmt();
        put16(&mut cnmt, 0x0e, u16::MAX);
        reseal_cnmt_digest(&mut cnmt);

        assert_eq!(
            load_fixture(&cnmt, CNMT_ENTRY_NAME),
            Err(VerifiedCnmtLoadError::Parse(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS))
        );
    }

    #[test]
    fn rejects_invalid_application_extended_header_even_with_valid_digest() {
        let mut cnmt = make_cnmt();
        put16(&mut cnmt, 0x0e, 0x0f);
        reseal_cnmt_digest(&mut cnmt);

        assert_eq!(
            load_fixture(&cnmt, CNMT_ENTRY_NAME),
            Err(VerifiedCnmtLoadError::ExtendedHeader(HEADER_SIZE_MISMATCH))
        );
    }

    #[test]
    fn automatic_discovery_rejects_missing_cnmt_entry() {
        let cnmt = make_cnmt();
        let (fs_header, storage, info) = make_verified_nca_fixture_named(&cnmt, "not-cnmt.bin");
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        )
        .unwrap();

        assert_eq!(
            load_verified_cnmt_from_nca_pfs0_auto(&verified),
            Err(VerifiedCnmtLoadError::NoCnmtEntry)
        );
    }

    #[test]
    fn automatic_discovery_rejects_multiple_cnmt_entries() {
        let cnmt = make_cnmt();
        let (fs_header, storage, info) = make_verified_nca_fixture_entries(&[
            ("0100abcd12340000.cnmt", &cnmt),
            ("0100abcd12340800.cnmt", &cnmt),
        ]);
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        )
        .unwrap();

        assert_eq!(
            load_verified_cnmt_from_nca_pfs0_auto(&verified),
            Err(VerifiedCnmtLoadError::MultipleCnmtEntries)
        );
    }

    #[test]
    fn automatically_discovers_title_id_named_cnmt_entry() {
        let cnmt = make_cnmt();
        let (fs_header, storage, info) = make_verified_nca_fixture_named(
            &cnmt,
            "0100abcd12340000.cnmt",
        );
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        )
        .unwrap();

        let parsed = load_verified_cnmt_from_nca_pfs0_auto(&verified).unwrap();
        assert_eq!(parsed.summary.title_id, 0x0100_abcd_1234_0000);
        assert_eq!(parsed.summary.trailing_digest_verified, 1);
    }

    #[test]
    fn missing_cnmt_entry_is_rejected() {
        let cnmt = make_cnmt();
        assert_eq!(
            load_fixture(&cnmt, "missing.cnmt"),
            Err(VerifiedCnmtLoadError::Pfs0(Pfs0Error::EntryNotFound))
        );
    }

    #[test]
    fn pool_aware_cnmt_loader_charges_retained_metadata_until_last_owner_drops() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        };

        let cnmt = make_cnmt();
        let (fs_header, storage, info) = make_verified_nca_fixture(&cnmt);
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();

        let parsed = load_verified_cnmt_from_nca_pfs0_with_memory_pools(
            &verified,
            CNMT_ENTRY_NAME,
            &pools,
        ).unwrap();
        assert_eq!(parsed.summary().title_id, 0x0100_abcd_1234_0000);
        let retained = pools.snapshot().system_core_used_bytes;
        assert!(retained > 0);

        let parsed = Arc::new(parsed);
        let shared_owner = Arc::clone(&parsed);
        drop(parsed);
        assert_eq!(pools.snapshot().system_core_used_bytes, retained);
        drop(shared_owner);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn pool_aware_cnmt_loader_refuses_input_when_system_temporary_budget_is_full() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, SYSTEM_CORE_DISCIPLINE_BYTES,
        };

        let cnmt = make_cnmt();
        let (fs_header, storage, info) = make_verified_nca_fixture(&cnmt);
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let filler = pools.reserve_system_core(SYSTEM_CORE_DISCIPLINE_BYTES).unwrap();

        let load_result = load_verified_cnmt_from_nca_pfs0_with_memory_pools(
            &verified,
            CNMT_ENTRY_NAME,
            &pools,
        );
        // PFS0 parser and CNMT allocation failures share the dedicated
        // memory-pool error class at this loader boundary.
        assert!(matches!(
            load_result,
            Err(VerifiedCnmtLoadError::MemoryPool(
                GuestMemoryPoolError::PoolExhausted,
            )),
        ));
        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            SYSTEM_CORE_DISCIPLINE_BYTES,
        );

        drop(filler);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

}
