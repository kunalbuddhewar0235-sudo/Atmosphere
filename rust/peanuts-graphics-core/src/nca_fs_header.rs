//! Safe parsing of NCA filesystem headers and verified PFS0 data views.
//!
//! This module deliberately exposes only the contiguous, two-layer
//! HierarchicalSha256Hash PFS0 path. Sparse, compression, patch, extended-CTR,
//! AES-XTS, and other hash layouts are rejected rather than misinterpreted.

use crate::{
    nca_section_integrity::NcaSectionIntegrityResultFfi,
    package::{ReadAt, SourceReadError},
};

pub const NCA_FS_HEADER_SIZE: usize = 0x200;
pub const SUPPORTED_FS_HEADER_VERSION: u16 = 2;
pub const NCA_SECTOR_SIZE: u64 = 0x200;
pub const HASH_TYPE_HIERARCHICAL_SHA256: u8 = 2;
pub const ENCRYPTION_NONE: u8 = 1;
pub const ENCRYPTION_AES_CTR: u8 = 3;

const PATCH_INFO_OFFSET: usize = 0x100;
const AES_CTR_UPPER_IV_OFFSET: usize = 0x140;
const SPARSE_INFO_OFFSET: usize = 0x148;
const COMPRESSION_INFO_OFFSET: usize = 0x178;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NcaFsType {
    RomFs = 0,
    PartitionFs = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NcaHashType {
    Auto = 0,
    None = 1,
    HierarchicalSha256 = 2,
    HierarchicalIntegrity = 3,
    AutoSha3 = 4,
    HierarchicalSha3_256 = 5,
    HierarchicalIntegritySha3 = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NcaEncryptionType {
    Auto = 0,
    None = 1,
    AesXts = 2,
    AesCtr = 3,
    AesCtrEx = 4,
    AesCtrSkipLayerHash = 5,
    AesCtrExSkipLayerHash = 6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NcaMetadataHashType {
    None = 0,
    HierarchicalIntegrity = 1,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NcaFsRegion {
    pub offset: u64,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NcaFsHeaderError {
    HeaderTooSmall,
    UnsupportedVersion(u16),
    InvalidFileSystemType(u8),
    InvalidHashType(u8),
    InvalidEncryptionType(u8),
    InvalidMetadataHashType(u8),
    InvalidRegion,
    UnsupportedStorageTransform,
    UnsupportedPfs0Layout,
    IntegrityNotVerified,
    IntegrityVerificationFailed {
        error_code: i32,
        error_name: &'static str,
        blocks_verified: u64,
        mismatch_block_index: Option<u64>,
        failing_block_offset_bytes: Option<u64>,
        section_start_sector: u32,
        section_end_sector: u32,
        section_offset_bytes: u64,
        data_offset_bytes: u64,
        data_size_bytes: u64,
        hash_block_size: u32,
        hash_region_offset: u64,
        hash_region_size: u64,
        data_region_offset: u64,
        data_region_size: u64,
        encryption_type: NcaEncryptionType,
    },
    SourceChanged,
    SectionRangeInvalid,
    DataRegionOutOfBounds,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaFsHeaderMetadata {
    pub version: u16,
    pub fs_type: NcaFsType,
    pub hash_type: NcaHashType,
    pub encryption_type: NcaEncryptionType,
    pub metadata_hash_type: NcaMetadataHashType,
    pub aes_ctr_upper_iv: u64,
    pub hash_block_size: u32,
    pub hash_layer_count: u32,
    pub hash_region: NcaFsRegion,
    pub data_region: NcaFsRegion,
    pub has_patch_layer: bool,
    pub has_sparse_layer: bool,
    pub has_compression_layer: bool,
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn parse_region(bytes: &[u8], offset: usize) -> Result<NcaFsRegion, NcaFsHeaderError> {
    let region = NcaFsRegion {
        offset: read_u64(bytes, offset),
        size: read_u64(bytes, offset + 8),
    };
    if region.offset == 0 && region.size == 0 {
        return Ok(region);
    }
    if region.size == 0
        || region.offset > i64::MAX as u64
        || region.size > i64::MAX as u64
        || region.offset.checked_add(region.size).is_none()
    {
        return Err(NcaFsHeaderError::InvalidRegion);
    }
    Ok(region)
}

pub fn parse_nca_fs_header(bytes: &[u8]) -> Result<NcaFsHeaderMetadata, NcaFsHeaderError> {
    if bytes.len() < NCA_FS_HEADER_SIZE {
        return Err(NcaFsHeaderError::HeaderTooSmall);
    }

    let version = read_u16(bytes, 0);
    if version != SUPPORTED_FS_HEADER_VERSION {
        return Err(NcaFsHeaderError::UnsupportedVersion(version));
    }

    let fs_type = match bytes[2] {
        0 => NcaFsType::RomFs,
        1 => NcaFsType::PartitionFs,
        other => return Err(NcaFsHeaderError::InvalidFileSystemType(other)),
    };
    let hash_type = match bytes[3] {
        0 => NcaHashType::Auto,
        1 => NcaHashType::None,
        2 => NcaHashType::HierarchicalSha256,
        3 => NcaHashType::HierarchicalIntegrity,
        4 => NcaHashType::AutoSha3,
        5 => NcaHashType::HierarchicalSha3_256,
        6 => NcaHashType::HierarchicalIntegritySha3,
        other => return Err(NcaFsHeaderError::InvalidHashType(other)),
    };
    let encryption_type = match bytes[4] {
        0 => NcaEncryptionType::Auto,
        1 => NcaEncryptionType::None,
        2 => NcaEncryptionType::AesXts,
        3 => NcaEncryptionType::AesCtr,
        4 => NcaEncryptionType::AesCtrEx,
        5 => NcaEncryptionType::AesCtrSkipLayerHash,
        6 => NcaEncryptionType::AesCtrExSkipLayerHash,
        other => return Err(NcaFsHeaderError::InvalidEncryptionType(other)),
    };
    let metadata_hash_type = match bytes[5] {
        0 => NcaMetadataHashType::None,
        1 => NcaMetadataHashType::HierarchicalIntegrity,
        other => return Err(NcaFsHeaderError::InvalidMetadataHashType(other)),
    };

    let hash_region = parse_region(bytes, 0x30)?;
    let data_region = parse_region(bytes, 0x40)?;
    let hash_block_size = read_u32(bytes, 0x28);
    let hash_layer_count = read_u32(bytes, 0x2c);

    let has_patch_layer =
        read_u64(bytes, PATCH_INFO_OFFSET) != 0
            || read_u64(bytes, PATCH_INFO_OFFSET + 8) != 0
            || read_u64(bytes, PATCH_INFO_OFFSET + 0x20) != 0
            || read_u64(bytes, PATCH_INFO_OFFSET + 0x28) != 0;

    let has_sparse_layer =
        read_u64(bytes, SPARSE_INFO_OFFSET) != 0
            || read_u64(bytes, SPARSE_INFO_OFFSET + 8) != 0
            || read_u64(bytes, SPARSE_INFO_OFFSET + 0x20) != 0
            || read_u16(bytes, SPARSE_INFO_OFFSET + 0x28) != 0;

    let has_compression_layer =
        read_u64(bytes, COMPRESSION_INFO_OFFSET) != 0
            || read_u64(bytes, COMPRESSION_INFO_OFFSET + 8) != 0;

    let aes_ctr_upper_iv = read_u64(bytes, AES_CTR_UPPER_IV_OFFSET);

    Ok(NcaFsHeaderMetadata {
        version,
        fs_type,
        hash_type,
        encryption_type,
        metadata_hash_type,
        aes_ctr_upper_iv,
        hash_block_size,
        hash_layer_count,
        hash_region,
        data_region,
        has_patch_layer,
        has_sparse_layer,
        has_compression_layer,
    })
}

impl NcaFsHeaderMetadata {
    pub fn validate_contiguous_hashed_pfs0(&self) -> Result<(), NcaFsHeaderError> {
        if self.fs_type != NcaFsType::PartitionFs
            || self.hash_type != NcaHashType::HierarchicalSha256
            || self.hash_layer_count != 2
            || self.hash_region.size == 0
            || self.data_region.size == 0
            || self.hash_block_size == 0
            || !self.hash_block_size.is_power_of_two()
            || !matches!(
                self.encryption_type,
                NcaEncryptionType::None | NcaEncryptionType::AesCtr
            )
            || self.metadata_hash_type != NcaMetadataHashType::None
        {
            return Err(NcaFsHeaderError::UnsupportedPfs0Layout);
        }

        if self.has_patch_layer || self.has_sparse_layer || self.has_compression_layer {
            return Err(NcaFsHeaderError::UnsupportedStorageTransform);
        }
        Ok(())
    }
}

/// Verify a contiguous PartitionFS section and return its PFS0 data region.
///
/// The integrity result is produced internally and cannot be supplied or
/// fabricated by callers. The returned view is tied to the exact section
/// source and metadata that were verified.
pub fn verify_nca_section_and_open_pfs0<'a>(
    fs_header: &[u8],
    fs_info: crate::nca_section_integrity::NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    plaintext_section: &'a dyn ReadAt,
    aes_ctr_plaintext_reads: bool,
) -> Result<NcaVerifiedDataSource<'a>, NcaFsHeaderError> {
    verify_nca_section_and_open_pfs0_inner(
        fs_header,
        fs_info,
        nca_entry_size,
        plaintext_section,
        aes_ctr_plaintext_reads,
        None,
    )
}

/// Pool-aware verifier used by production authenticated title loading. The
/// scratch reservation is held only while the hierarchical hash tree is read.
pub fn verify_nca_section_and_open_pfs0_with_memory_pools<'a>(
    fs_header: &[u8],
    fs_info: crate::nca_section_integrity::NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    plaintext_section: &'a dyn ReadAt,
    aes_ctr_plaintext_reads: bool,
    memory_pools: &crate::guest_memory_pools::GuestMemoryPools,
) -> Result<NcaVerifiedDataSource<'a>, NcaFsHeaderError> {
    verify_nca_section_and_open_pfs0_inner(
        fs_header,
        fs_info,
        nca_entry_size,
        plaintext_section,
        aes_ctr_plaintext_reads,
        Some(memory_pools),
    )
}

fn integrity_error_name(error: i32) -> &'static str {
    match error {
        1 => "INVALID_INPUT",
        2 => "HEADER_TOO_SMALL",
        3 => "INVALID_SECTION_RANGE",
        4 => "SECTION_OUT_OF_BOUNDS",
        5 => "INVALID_FILE_SYSTEM_TYPE",
        6 => "UNSUPPORTED_HASH_TYPE",
        7 => "UNSUPPORTED_ENCRYPTION_TYPE",
        10 => "UNSUPPORTED_STORAGE_TRANSFORM",
        11 => "INVALID_LAYER_COUNT",
        12 => "INVALID_BLOCK_SIZE",
        13 => "INVALID_REGION",
        14 => "REGIONS_OVERLAP",
        15 => "HASH_REGION_TOO_LARGE",
        16 => "HASH_REGION_TOO_SMALL",
        17 => "ALLOCATION_FAILURE",
        18 => "SOURCE_READ_FAILURE",
        19 => "MASTER_HASH_MISMATCH",
        20 => "DATA_HASH_MISMATCH",
        21 => "SYSTEM_MEMORY_BUDGET_EXCEEDED",
        _ => "UNKNOWN_INTEGRITY_ERROR",
    }
}

fn integrity_verification_error(
    integrity: &NcaSectionIntegrityResultFfi,
    metadata: &NcaFsHeaderMetadata,
    start_sector: u32,
    end_sector: u32,
) -> NcaFsHeaderError {
    let mismatch_block_index = (integrity.mismatch_block_index != u64::MAX)
        .then_some(integrity.mismatch_block_index);
    // The verifier's FFI result intentionally leaves geometry fields zeroed
    // on early failure. Derive diagnostic geometry from the already-validated
    // filesystem header and section range instead of reporting those zeros.
    let section_offset_bytes = u64::from(start_sector).saturating_mul(NCA_SECTOR_SIZE);
    let data_offset_bytes = section_offset_bytes.saturating_add(metadata.data_region.offset);
    let failing_block_offset_bytes = mismatch_block_index
        .and_then(|index| index.checked_mul(u64::from(metadata.hash_block_size)))
        .and_then(|offset| data_offset_bytes.checked_add(offset));

    NcaFsHeaderError::IntegrityVerificationFailed {
        error_code: integrity.error,
        error_name: integrity_error_name(integrity.error),
        blocks_verified: integrity.blocks_verified,
        mismatch_block_index,
        failing_block_offset_bytes,
        section_start_sector: start_sector,
        section_end_sector: end_sector,
        section_offset_bytes,
        data_offset_bytes,
        data_size_bytes: metadata.data_region.size,
        hash_block_size: metadata.hash_block_size,
        hash_region_offset: metadata.hash_region.offset,
        hash_region_size: metadata.hash_region.size,
        data_region_offset: metadata.data_region.offset,
        data_region_size: metadata.data_region.size,
        encryption_type: metadata.encryption_type,
    }
}

fn verify_nca_section_and_open_pfs0_inner<'a>(
    fs_header: &[u8],
    fs_info: crate::nca_section_integrity::NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    plaintext_section: &'a dyn ReadAt,
    aes_ctr_plaintext_reads: bool,
    memory_pools: Option<&crate::guest_memory_pools::GuestMemoryPools>,
) -> Result<NcaVerifiedDataSource<'a>, NcaFsHeaderError> {
    let metadata = parse_nca_fs_header(fs_header)?;
    metadata.validate_contiguous_hashed_pfs0()?;

    if !plaintext_section.is_stable() {
        return Err(NcaFsHeaderError::SourceChanged);
    }

    let start_sector = u64::from(fs_info.start_sector);
    let end_sector = u64::from(fs_info.end_sector);
    if start_sector.checked_mul(NCA_SECTOR_SIZE)
        .is_none_or(|offset| offset < crate::nca_crypto::NCA_HEADER_REGION_SIZE as u64)
        || end_sector <= start_sector {
        return Err(NcaFsHeaderError::SectionRangeInvalid);
    }
    let expected_section_size = (end_sector - start_sector)
        .checked_mul(NCA_SECTOR_SIZE)
        .ok_or(NcaFsHeaderError::SectionRangeInvalid)?;
    if plaintext_section.len() != expected_section_size {
        return Err(NcaFsHeaderError::SourceChanged);
    }

    let integrity = crate::nca_section_integrity::verify_nca_section_integrity_from_source_with_memory_pools(
        fs_header,
        fs_info,
        nca_entry_size,
        plaintext_section,
        aes_ctr_plaintext_reads,
        memory_pools,
    );
    if integrity.error != 0 {
        return Err(integrity_verification_error(
            &integrity,
            &metadata,
            fs_info.start_sector,
            fs_info.end_sector,
        ));
    }
    if integrity.blocks_verified == 0 {
        return Err(NcaFsHeaderError::IntegrityNotVerified);
    }

    NcaVerifiedDataSource::from_integrity_result(
        plaintext_section,
        &metadata,
        fs_info.start_sector,
        fs_info.end_sector,
        &integrity,
    )
}

/// Read-only view of the data region from a successfully verified NCA section.
/// Its fields and integrity-result constructor are private so callers cannot
/// mint a verified view by constructing an FFI result structure themselves.
pub struct NcaVerifiedDataSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    data_offset: u64,
    data_size: u64,
}

impl<'a> NcaVerifiedDataSource<'a> {
    fn from_integrity_result(
        source: &'a dyn ReadAt,
        metadata: &NcaFsHeaderMetadata,
        start_sector: u32,
        end_sector: u32,
        integrity: &NcaSectionIntegrityResultFfi,
    ) -> Result<Self, NcaFsHeaderError> {
        metadata.validate_contiguous_hashed_pfs0()?;
        if integrity.error != 0 {
            return Err(integrity_verification_error(
                integrity,
                metadata,
                start_sector,
                end_sector,
            ));
        }
        if integrity.blocks_verified == 0 {
            return Err(NcaFsHeaderError::IntegrityNotVerified);
        }
        if !source.is_stable() {
            return Err(NcaFsHeaderError::SourceChanged);
        }

        let start_sector = u64::from(start_sector);
        let end_sector = u64::from(end_sector);
        if start_sector == 0 || end_sector <= start_sector {
            return Err(NcaFsHeaderError::SectionRangeInvalid);
        }

        let section_offset = start_sector
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaFsHeaderError::SectionRangeInvalid)?;
        let section_size = (end_sector - start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaFsHeaderError::SectionRangeInvalid)?;
        let source_len = source.len();
        if source_len != section_size {
            return Err(NcaFsHeaderError::SourceChanged);
        }

        let section_end = section_offset
            .checked_add(section_size)
            .ok_or(NcaFsHeaderError::SectionRangeInvalid)?;
        let data_end_relative = metadata.data_region.offset
            .checked_add(metadata.data_region.size)
            .ok_or(NcaFsHeaderError::DataRegionOutOfBounds)?;
        let hash_end_relative = metadata.hash_region.offset
            .checked_add(metadata.hash_region.size)
            .ok_or(NcaFsHeaderError::DataRegionOutOfBounds)?;

        if data_end_relative > section_size
            || hash_end_relative > section_size
            || (metadata.hash_region.offset < data_end_relative
                && metadata.data_region.offset < hash_end_relative)
        {
            return Err(NcaFsHeaderError::DataRegionOutOfBounds);
        }

        let expected_data_offset = section_offset
            .checked_add(metadata.data_region.offset)
            .ok_or(NcaFsHeaderError::DataRegionOutOfBounds)?;
        if expected_data_offset != integrity.data_offset_bytes
            || metadata.data_region.size != integrity.data_size_bytes
            || section_offset != integrity.section_offset_bytes
            || expected_data_offset >= section_end
        {
            return Err(NcaFsHeaderError::DataRegionOutOfBounds);
        }

        let expected_blocks = metadata.data_region.size / u64::from(metadata.hash_block_size)
            + u64::from(metadata.data_region.size % u64::from(metadata.hash_block_size) != 0);
        if expected_blocks != integrity.blocks_verified {
            return Err(NcaFsHeaderError::IntegrityNotVerified);
        }

        if !source.is_stable() || source.len() != source_len {
            return Err(NcaFsHeaderError::SourceChanged);
        }

        Ok(Self {
            source,
            source_len,
            data_offset: metadata.data_region.offset,
            data_size: metadata.data_region.size,
        })
    }

    pub fn data_size(&self) -> u64 {
        self.data_size
    }
}

impl ReadAt for NcaVerifiedDataSource<'_> {
    fn len(&self) -> u64 {
        if self.source.is_stable() && self.source.len() == self.source_len {
            self.data_size
        } else {
            0
        }
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.data_size || requested > self.data_size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.data_offset
            .checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source_len)?;
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

pub fn abi_self_check() -> bool {
    NCA_FS_HEADER_SIZE == 0x200
        && NCA_SECTOR_SIZE == 0x200
        && core::mem::size_of::<NcaFsRegion>() == 16
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nca_section_integrity::NcaFileSystemInfoFfi,
        package::{pfs0::Pfs0Archive, SliceSource},
    };

    fn pfs0_header() -> [u8; NCA_FS_HEADER_SIZE] {
        let mut header = [0u8; NCA_FS_HEADER_SIZE];
        header[0..2].copy_from_slice(&SUPPORTED_FS_HEADER_VERSION.to_le_bytes());
        header[2] = NcaFsType::PartitionFs as u8;
        header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        header[4] = ENCRYPTION_NONE;
        header[5] = NcaMetadataHashType::None as u8;
        header[0x28..0x2c].copy_from_slice(&0x400u32.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&2u32.to_le_bytes());
        header[0x30..0x38].copy_from_slice(&0x200u64.to_le_bytes());
        header[0x38..0x40].copy_from_slice(&0x60u64.to_le_bytes());
        header[0x40..0x48].copy_from_slice(&0x1000u64.to_le_bytes());
        header[0x48..0x50].copy_from_slice(&0x805u64.to_le_bytes());
        header
    }

    fn update_integrity_hashes(
        fs_header: &mut [u8; NCA_FS_HEADER_SIZE],
        storage: &mut [u8],
        data_start: usize,
        data_size: usize,
        hash_start: usize,
        block_size: usize,
    ) {
        let mut block_count = 0usize;
        for offset in (0..data_size).step_by(block_size) {
            let size = core::cmp::min(block_size, data_size - offset);
            let digest = crate::sha256::digest(&storage[data_start + offset..data_start + offset + size]);
            let hash_offset = hash_start + block_count * 32;
            storage[hash_offset..hash_offset + 32].copy_from_slice(&digest);
            block_count += 1;
        }
        let hash_size = block_count * 32;
        let master = crate::sha256::digest(&storage[hash_start..hash_start + hash_size]);
        fs_header[0x08..0x28].copy_from_slice(&master);
    }

    fn make_pfs0_fixture() -> ([u8; NCA_FS_HEADER_SIZE], Vec<u8>, NcaFileSystemInfoFfi) {
        let mut fs_header = pfs0_header();
        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 6 + 0x5000 / 0x200,
            hash_sectors: 0,
            reserved: 0,
        };
        let section_offset = 0xC00usize;
        let section_size = 0x5000usize;
        let mut storage = vec![0u8; section_offset + section_size];

        let data_region_offset = 0x1000usize;
        let data_region_size = 0x805usize;
        let data_start = section_offset + data_region_offset;

        storage[data_start..data_start + 4].copy_from_slice(b"PFS0");
        storage[data_start + 4..data_start + 8].copy_from_slice(&1u32.to_le_bytes());
        storage[data_start + 8..data_start + 12].copy_from_slice(&9u32.to_le_bytes());

        let entry_offset = data_start + 0x10;
        storage[entry_offset..entry_offset + 8].copy_from_slice(&0u64.to_le_bytes());
        storage[entry_offset + 8..entry_offset + 16].copy_from_slice(&3u64.to_le_bytes());
        storage[entry_offset + 16..entry_offset + 20].copy_from_slice(&0u32.to_le_bytes());

        let strings_offset = data_start + 0x10 + 0x18;
        storage[strings_offset..strings_offset + 9].copy_from_slice(b"main.nso\0");
        let file_data_offset = data_start + 0x10 + 0x18 + 9;
        storage[file_data_offset..file_data_offset + 3].copy_from_slice(b"NSO");

        update_integrity_hashes(
            &mut fs_header,
            &mut storage,
            data_start,
            data_region_size,
            section_offset + 0x200,
            0x400,
        );
        (fs_header, storage, info)
    }

    #[test]
    fn maps_integrity_failure_codes_to_actionable_names() {
        assert_eq!(integrity_error_name(17), "ALLOCATION_FAILURE");
        assert_eq!(integrity_error_name(18), "SOURCE_READ_FAILURE");
        assert_eq!(integrity_error_name(19), "MASTER_HASH_MISMATCH");
        assert_eq!(integrity_error_name(20), "DATA_HASH_MISMATCH");
        assert_eq!(integrity_error_name(21), "SYSTEM_MEMORY_BUDGET_EXCEEDED");
        assert_eq!(integrity_error_name(-1), "UNKNOWN_INTEGRITY_ERROR");
    }

    #[test]
    fn parses_supported_partitionfs_header_and_layout() {
        let header = pfs0_header();
        let parsed = parse_nca_fs_header(&header).unwrap();
        parsed.validate_contiguous_hashed_pfs0().unwrap();
        assert_eq!(parsed.fs_type, NcaFsType::PartitionFs);
        assert_eq!(parsed.hash_type, NcaHashType::HierarchicalSha256);
        assert_eq!(parsed.hash_block_size, 0x400);
        assert_eq!(parsed.hash_layer_count, 2);
        assert_eq!(parsed.data_region, NcaFsRegion { offset: 0x1000, size: 0x805 });
    }

    #[test]
    fn rejects_invalid_header_enums_and_unsupported_transforms() {
        let mut header = pfs0_header();
        header[2] = 7;
        assert_eq!(parse_nca_fs_header(&header), Err(NcaFsHeaderError::InvalidFileSystemType(7)));
        header = pfs0_header();
        header[4] = 7;
        assert_eq!(parse_nca_fs_header(&header), Err(NcaFsHeaderError::InvalidEncryptionType(7)));
        header = pfs0_header();
        header[0x108..0x110].copy_from_slice(&0x10u64.to_le_bytes());
        let parsed = parse_nca_fs_header(&header).unwrap();
        assert_eq!(parsed.validate_contiguous_hashed_pfs0(), Err(NcaFsHeaderError::UnsupportedStorageTransform));
    }

    #[test]
    fn matches_atmosphere_power_of_two_hash_block_validation() {
        let mut header = pfs0_header();
        header[0x28..0x2c].copy_from_slice(&31u32.to_le_bytes());
        assert_eq!(
            parse_nca_fs_header(&header).unwrap().validate_contiguous_hashed_pfs0(),
            Err(NcaFsHeaderError::UnsupportedPfs0Layout)
        );

        // Atmosphère accepts any nonzero power-of-two block size. The NCA
        // verifier now streams oversized blocks instead of allocating them.
        for block_size in [16u32, 2 * 1024 * 1024] {
            header = pfs0_header();
            header[0x28..0x2c].copy_from_slice(&block_size.to_le_bytes());
            assert_eq!(
                parse_nca_fs_header(&header).unwrap().validate_contiguous_hashed_pfs0(),
                Ok(()),
            );
        }
    }

    #[test]
    fn rejects_short_header_and_wrong_version() {
        assert_eq!(parse_nca_fs_header(&[0u8; NCA_FS_HEADER_SIZE - 1]), Err(NcaFsHeaderError::HeaderTooSmall));
        let mut header = pfs0_header();
        header[0..2].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(parse_nca_fs_header(&header), Err(NcaFsHeaderError::UnsupportedVersion(1)));
    }

    #[test]
    fn verified_data_view_opens_streaming_pfs0_archive_only_after_hash_verification() {
        let (fs_header, storage, info) = make_pfs0_fixture();

        let section_offset = 0xC00usize;
        let section_size = 0x5000usize;
        let section = SliceSource::new(&storage[section_offset..section_offset + section_size]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();

        let archive = Pfs0Archive::parse(&verified).unwrap();
        assert_eq!(archive.find_entry("main.nso").unwrap().size, 3);
        assert_eq!(archive.read_entry("main.nso", 3).unwrap(), b"NSO");
    }

    #[test]
    fn verified_data_view_rejects_corrupt_section_before_pfs0_is_exposed() {
        let (fs_header, mut storage, info) = make_pfs0_fixture();
        let data_start = 0xC00usize + 0x1000;
        storage[data_start] ^= 0x80;
        let section = SliceSource::new(&storage[0xC00..0x5C00]);

        let error = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).err().expect("corrupted section must fail integrity verification");

        assert_eq!(
            error,
            NcaFsHeaderError::IntegrityVerificationFailed {
                error_code: 20,
                error_name: "DATA_HASH_MISMATCH",
                blocks_verified: 0,
                mismatch_block_index: Some(0),
                failing_block_offset_bytes: Some(0x1C00),
                section_start_sector: 6,
                section_end_sector: 6 + 0x5000 / 0x200,
                section_offset_bytes: 0xC00,
                data_offset_bytes: 0x1C00,
                data_size_bytes: 0x805,
                hash_block_size: 0x400,
                hash_region_offset: 0x200,
                hash_region_size: 0x60,
                data_region_offset: 0x1000,
                data_region_size: 0x805,
                encryption_type: NcaEncryptionType::None,
            }
        );
    }

    #[test]
    fn verified_data_view_rejects_invalid_ranges_and_section_length_mismatch() {
        let (fs_header, storage, mut info) = make_pfs0_fixture();
        let section = SliceSource::new(&storage[0xC00..0x5C00]);
        info.end_sector += 1;

        assert_eq!(
            verify_nca_section_and_open_pfs0(
                &fs_header,
                info,
                storage.len() as u64,
                &section,
                false,
            ).err(),
            Some(NcaFsHeaderError::SourceChanged)
        );

        info = NcaFileSystemInfoFfi {
            start_sector: 0,
            end_sector: 2,
            hash_sectors: 0,
            reserved: 0,
        };
        assert_eq!(
            verify_nca_section_and_open_pfs0(
                &fs_header,
                info,
                storage.len() as u64,
                &section,
                false,
            ).err(),
            Some(NcaFsHeaderError::SectionRangeInvalid)
        );
    }
}
