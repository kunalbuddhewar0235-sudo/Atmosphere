//! Bounded, owned, IVFC-verified Switch Program NCA RomFS reader.
//!
//! Reads directly from an owned `Arc<dyn ReadAt + Send + Sync>` package source
//! (such as an Android SAF `FileSource`) in `<= 1 MiB` positional chunks with
//! zero full-RomFS RAM copies, keeping Nothing Phone 3a (A059) within its guest
//! memory ceiling and UFS 2.2 read policy.
//!
//! Layout follows `libraries/libstratosphere/include/stratosphere/fssystem/fssystem_nca_header.hpp`
//! (`NcaFsHeader::HashData::IntegrityMetaInfo`, magic `IVFC`, version `0x00020000`)
//! and read-only `IntegrityVerificationStorage::CalcBlockHash` (un-salted SHA-256).

use std::sync::Arc;

use crate::{
    cnmt_catalog::VerifiedPackageCatalog,
    cnmt_title_loader::VerifiedCnmt,
    nca_crypto::{
        decrypt_aes_ctr_at_offset, decrypt_aes_ctr_key, decrypt_nca_header_region,
        DecryptedNcaHeader, NcaCryptoError, SecretKey16, NCA_HEADER_REGION_SIZE,
        SECTION_HEADER_OFFSET, SECTION_HEADER_SIZE,
    },
    nca_fs_header::{
        NcaEncryptionType, NcaFsType, NcaHashType, NcaMetadataHashType, NCA_SECTOR_SIZE,
    },
    nca_filesystem::resolve_package_title_key_with_source,
    nca_header_signature::{verify_production_nca_header_sign1, NcaHeaderSign1Error},
    nca_prod_keys::{parse_header_key_safe, parse_key_area_access_key_safe},
    package::{pfs0::Pfs0Archive, ReadAt, SourceReadError},
    romfs::{RomFsError, RomFsSource, MAX_ROMFS_READ_BYTES},
    sha256,
    title_program_loader::{select_program_record, NCA_CONTENT_TYPE_PROGRAM},
};
use zeroize::Zeroize;

/// Switch CNMT PackagedContentInfo::ContentType value for Data content.
pub const CNMT_CONTENT_TYPE_DATA: u8 = 2;
/// Switch NCA main-header content type for Data NCA.
pub const NCA_CONTENT_TYPE_DATA: u8 = 4;
pub const IVFC_MAGIC: [u8; 4] = *b"IVFC";
pub const IVFC_VERSION_MAJOR_MASK: u32 = 0xFFFF_0000;
pub const IVFC_SUPPORTED_VERSION: u32 = 0x0002_0000;
pub const IVFC_MASTER_HASH_SIZE: u32 = 0x20;
pub const IVFC_MIN_LAYER_COUNT: u32 = 2;
pub const IVFC_MAX_LAYER_COUNT: u32 = 7;
pub const IVFC_MIN_BLOCK_ORDER: i32 = 5; // 32 bytes
pub const IVFC_MAX_BLOCK_ORDER: i32 = 20; // 1 MiB (matches MAX_ROMFS_READ_BYTES)
pub const IVFC_HASH_SIZE: usize = 32;

const IVFC_META_OFFSET: usize = 0x08;
const IVFC_LEVEL_INFO_OFFSET: usize = 0x18;
const IVFC_LEVEL_INFO_STRIDE: usize = 24;
const IVFC_MASTER_HASH_OFFSET: usize = 0xC8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IvfcLevelInfo {
    pub offset: u64,
    pub size: u64,
    pub block_order: u32,
    pub block_size: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IvfcMetaInfo {
    pub max_layers: usize,
    /// `levels[0..max_layers - 1]`; `levels[max_layers - 2]` is the data layer.
    pub levels: [IvfcLevelInfo; (IVFC_MAX_LAYER_COUNT - 1) as usize],
    pub master_hash: [u8; IVFC_HASH_SIZE],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NcaRomFsError {
    HeaderKeyParse(i32),
    KeyAreaKeyParse(i32),
    HeaderRead(SourceReadError),
    HeaderCrypto(NcaCryptoError),
    HeaderSign1(NcaHeaderSign1Error),
    SourceChanged,
    MissingProgramRecord,
    ProgramNotFoundInPackage,
    UnsupportedFsType,
    UnsupportedHashType(u8),
    InvalidDlcTitleIdentity,
    UnsupportedEncryption(u8),
    UnsupportedStorageTransform,
    Bktr(crate::bktr::BktrError),
    InvalidIvfcHeader,
    SectionRangeInvalid,
    RightsIdRequiresTitleKey,
    TitleKeyLookup,
    KeyAreaUnwrap(NcaCryptoError),
    IntegrityMismatch { level: usize, block_index: u64 },
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn read_i32_le(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn read_i64_le(buf: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes(buf[off..off + 2].try_into().unwrap())
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

/// Common fields shared by all v2 NCA FS headers (`0x00..0x06`, `0x100..0x188`)
/// without misinterpreting `IntegrityMetaInfo` bytes `0x30..0x50` as
/// `HierarchicalSha256` region entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RomFsSectionHeaderFields {
    pub fs_type: NcaFsType,
    pub hash_type: NcaHashType,
    pub encryption_type: NcaEncryptionType,
    pub metadata_hash_type: NcaMetadataHashType,
    pub aes_ctr_upper_iv: u64,
    pub has_patch_layer: bool,
    pub has_sparse_layer: bool,
    pub has_compression_layer: bool,
}

fn parse_romfs_fs_header_fields(fs_header: &[u8]) -> Result<RomFsSectionHeaderFields, NcaRomFsError> {
    if fs_header.len() < SECTION_HEADER_SIZE {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }
    if read_u16_le(fs_header, 0) != 2 {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }
    let fs_type = match fs_header[2] {
        0 => NcaFsType::RomFs,
        1 => NcaFsType::PartitionFs,
        _ => return Err(NcaRomFsError::UnsupportedFsType),
    };
    let hash_type = match fs_header[3] {
        0 => NcaHashType::Auto,
        1 => NcaHashType::None,
        2 => NcaHashType::HierarchicalSha256,
        3 => NcaHashType::HierarchicalIntegrity,
        4 => NcaHashType::AutoSha3,
        5 => NcaHashType::HierarchicalSha3_256,
        6 => NcaHashType::HierarchicalIntegritySha3,
        other => return Err(NcaRomFsError::UnsupportedHashType(other)),
    };
    let encryption_type = match fs_header[4] {
        0 => NcaEncryptionType::Auto,
        1 => NcaEncryptionType::None,
        2 => NcaEncryptionType::AesXts,
        3 => NcaEncryptionType::AesCtr,
        4 => NcaEncryptionType::AesCtrEx,
        5 => NcaEncryptionType::AesCtrSkipLayerHash,
        6 => NcaEncryptionType::AesCtrExSkipLayerHash,
        other => return Err(NcaRomFsError::UnsupportedEncryption(other)),
    };
    let metadata_hash_type = match fs_header[5] {
        0 => NcaMetadataHashType::None,
        1 => NcaMetadataHashType::HierarchicalIntegrity,
        _ => return Err(NcaRomFsError::UnsupportedStorageTransform),
    };
    let has_patch_layer = read_u64_le(fs_header, 0x100) != 0
        || read_u64_le(fs_header, 0x108) != 0
        || read_u64_le(fs_header, 0x120) != 0
        || read_u64_le(fs_header, 0x128) != 0;
    let has_sparse_layer = read_u64_le(fs_header, 0x148) != 0
        || read_u64_le(fs_header, 0x150) != 0
        || read_u64_le(fs_header, 0x168) != 0
        || read_u16_le(fs_header, 0x170) != 0;
    let has_compression_layer =
        read_u64_le(fs_header, 0x178) != 0 || read_u64_le(fs_header, 0x180) != 0;
    Ok(RomFsSectionHeaderFields {
        fs_type,
        hash_type,
        encryption_type,
        metadata_hash_type,
        aes_ctr_upper_iv: read_u64_le(fs_header, 0x140),
        has_patch_layer,
        has_sparse_layer,
        has_compression_layer,
    })
}

/// Parse and structurally validate `NcaFsHeader::HashData::IntegrityMetaInfo`.
pub fn parse_ivfc_meta_info(
    fs_header: &[u8],
    section_size: u64,
) -> Result<(RomFsSectionHeaderFields, IvfcMetaInfo), NcaRomFsError> {
    parse_ivfc_meta_info_internal(fs_header, section_size, false)
}

fn parse_ivfc_meta_info_internal(
    fs_header: &[u8],
    section_size: u64,
    allow_bktr_patch_layer: bool,
) -> Result<(RomFsSectionHeaderFields, IvfcMetaInfo), NcaRomFsError> {
    let fs_meta = parse_romfs_fs_header_fields(fs_header)?;
    if fs_meta.fs_type != NcaFsType::RomFs {
        return Err(NcaRomFsError::UnsupportedFsType);
    }
    if fs_meta.hash_type != NcaHashType::HierarchicalIntegrity {
        return Err(NcaRomFsError::UnsupportedHashType(fs_meta.hash_type as u8));
    }
    if !matches!(
        fs_meta.encryption_type,
        NcaEncryptionType::None | NcaEncryptionType::AesCtr
    ) {
        return Err(NcaRomFsError::UnsupportedEncryption(
            fs_meta.encryption_type as u8,
        ));
    }
    if fs_meta.metadata_hash_type != NcaMetadataHashType::None
        || (fs_meta.has_patch_layer && !allow_bktr_patch_layer)
        || fs_meta.has_sparse_layer
        || fs_meta.has_compression_layer
    {
        return Err(NcaRomFsError::UnsupportedStorageTransform);
    }

    if fs_header[IVFC_META_OFFSET..IVFC_META_OFFSET + 4] != IVFC_MAGIC {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }
    let ivfc_ver = read_u32_le(fs_header, IVFC_META_OFFSET + 4);
    if (ivfc_ver & IVFC_VERSION_MAJOR_MASK) != IVFC_SUPPORTED_VERSION {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }
    let master_hash_size = read_u32_le(fs_header, IVFC_META_OFFSET + 8);
    let max_layers = read_u32_le(fs_header, IVFC_META_OFFSET + 12);
    if master_hash_size != IVFC_MASTER_HASH_SIZE
        || !(IVFC_MIN_LAYER_COUNT..=IVFC_MAX_LAYER_COUNT).contains(&max_layers)
    {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }

    let active_levels = (max_layers - 1) as usize;
    let empty = IvfcLevelInfo {
        offset: 0,
        size: 0,
        block_order: 0,
        block_size: 0,
    };
    let mut levels = [empty; (IVFC_MAX_LAYER_COUNT - 1) as usize];
    for (i, slot) in levels.iter_mut().take(active_levels).enumerate() {
        let base = IVFC_LEVEL_INFO_OFFSET + i * IVFC_LEVEL_INFO_STRIDE;
        let off_i = read_i64_le(fs_header, base);
        let sz_i = read_i64_le(fs_header, base + 8);
        let order_i = read_i32_le(fs_header, base + 16);
        if off_i < 0
            || sz_i <= 0
            || !(IVFC_MIN_BLOCK_ORDER..=IVFC_MAX_BLOCK_ORDER).contains(&order_i)
        {
            return Err(NcaRomFsError::InvalidIvfcHeader);
        }
        let offset = off_i as u64;
        let size = sz_i as u64;
        let block_order = order_i as u32;
        let block_size = 1u64 << block_order;
        let end = offset
            .checked_add(size)
            .ok_or(NcaRomFsError::InvalidIvfcHeader)?;
        if end > section_size {
            return Err(NcaRomFsError::SectionRangeInvalid);
        }
        *slot = IvfcLevelInfo {
            offset,
            size,
            block_order,
            block_size,
        };
    }

    // Master hash covers one single hash block of level 0.
    if levels[0].size > levels[0].block_size {
        return Err(NcaRomFsError::InvalidIvfcHeader);
    }

    // Reject overlapping active IVFC levels.
    for i in 0..active_levels {
        let a_end = levels[i].offset + levels[i].size;
        for j in (i + 1)..active_levels {
            let b_end = levels[j].offset + levels[j].size;
            if levels[i].offset < b_end && levels[j].offset < a_end {
                return Err(NcaRomFsError::InvalidIvfcHeader);
            }
        }
    }

    let mut master_hash = [0u8; IVFC_HASH_SIZE];
    master_hash.copy_from_slice(&fs_header[IVFC_MASTER_HASH_OFFSET..IVFC_MASTER_HASH_OFFSET + 32]);

    Ok((
        fs_meta,
        IvfcMetaInfo {
            max_layers: max_layers as usize,
            levels,
            master_hash,
        },
    ))
}

/// Owned slice adapter over a thread-safe `ReadAt` archive (e.g., an NSP file).
pub struct OwnedRangeReadAt {
    source: Arc<dyn ReadAt + Send + Sync>,
    source_len: u64,
    entry_offset: u64,
    entry_size: u64,
}

impl OwnedRangeReadAt {
    pub fn new(
        source: Arc<dyn ReadAt + Send + Sync>,
        entry_offset: u64,
        entry_size: u64,
    ) -> Result<Self, NcaRomFsError> {
        if !source.is_stable() {
            return Err(NcaRomFsError::SourceChanged);
        }
        let source_len = source.len();
        let end = entry_offset
            .checked_add(entry_size)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        if entry_size == 0 || end > source_len {
            return Err(NcaRomFsError::SectionRangeInvalid);
        }
        Ok(Self {
            source,
            source_len,
            entry_offset,
            entry_size,
        })
    }
}

impl ReadAt for OwnedRangeReadAt {
    fn len(&self) -> u64 {
        if self.is_stable() {
            self.entry_size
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
        let req = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.entry_size || req > self.entry_size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let abs = self
            .entry_offset
            .checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(abs, output, self.source_len)
    }
}

/// Owned, plaintext (optional AES-CTR) reader for one NCA section.
struct OwnedSectionReader {
    nca: OwnedRangeReadAt,
    section_offset: u64,
    section_size: u64,
    ctr_key: Option<(SecretKey16, u64)>,
}

impl OwnedSectionReader {
    fn read_plain(&self, section_rel_offset: u64, out: &mut [u8]) -> Result<(), SourceReadError> {
        let req = u64::try_from(out.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if section_rel_offset > self.section_size || req > self.section_size - section_rel_offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let abs_nca_offset = self
            .section_offset
            .checked_add(section_rel_offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.nca.read_at(abs_nca_offset, out)?;
        if let Some((ref key, upper_iv)) = self.ctr_key {
            if decrypt_aes_ctr_at_offset(out, key.as_bytes(), upper_iv, abs_nca_offset).is_err() {
                out.zeroize();
                return Err(SourceReadError::ReadFailed);
            }
        }
        Ok(())
    }
}

impl ReadAt for OwnedSectionReader {
    fn len(&self) -> u64 {
        if self.nca.is_stable() { self.section_size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.nca.is_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        self.read_plain(offset, output)
    }
}

/// Positional `RomFsSource` over an IVFC-verified NCA RomFS section.
///
/// Every read verifies the full IVFC SHA-256 block chain up to `master_hash`
/// using strictly bounded scratch memory (`<= 1 MiB` per block).
pub struct NcaRomFsSource {
    section: Arc<dyn ReadAt + Send + Sync>,
    ivfc: IvfcMetaInfo,
}

impl NcaRomFsSource {
    pub fn open_section(
        nca: OwnedRangeReadAt,
        fs_header: &[u8],
        section_offset: u64,
        section_size: u64,
        ctr_key: Option<(SecretKey16, u64)>,
    ) -> Result<Self, NcaRomFsError> {
        let (fs_meta, ivfc) = parse_ivfc_meta_info(fs_header, section_size)?;
        match (fs_meta.encryption_type, ctr_key.is_some()) {
            (NcaEncryptionType::None, false) | (NcaEncryptionType::AesCtr, true) => {}
            (NcaEncryptionType::AesCtr, false) => {
                return Err(NcaRomFsError::RightsIdRequiresTitleKey);
            }
            _ => {
                return Err(NcaRomFsError::UnsupportedEncryption(
                    fs_meta.encryption_type as u8,
                ));
            }
        }
        let nca_end = section_offset
            .checked_add(section_size)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        if section_size == 0 || nca_end > nca.len() {
            return Err(NcaRomFsError::SectionRangeInvalid);
        }
        Ok(Self {
            section: Arc::new(OwnedSectionReader {
                nca,
                section_offset,
                section_size,
                ctr_key,
            }),
            ivfc,
        })
    }

    /// Open a BKTR-relocated update RomFS and verify its IVFC tree over
    /// the *virtual* post-relocation storage. Both supplied sources must
    /// already be authenticated, immutable section views; the patch source
    /// must be plaintext AES-CTR where applicable. AES-CTR-EX, sparse,
    /// compressed, and patch-meta-hash variants fail closed until their
    /// metadata authentication/decryption layer is connected here.
    pub fn open_bktr_update_section(
        original_indirectable_storage: Arc<dyn ReadAt + Send + Sync>,
        patch_section_plaintext: Arc<dyn ReadAt + Send + Sync>,
        fs_header: &[u8],
    ) -> Result<Self, NcaRomFsError> {
        let fs_meta = parse_romfs_fs_header_fields(fs_header)?;
        if fs_meta.fs_type != NcaFsType::RomFs {
            return Err(NcaRomFsError::UnsupportedFsType);
        }
        if fs_meta.hash_type != NcaHashType::HierarchicalIntegrity {
            return Err(NcaRomFsError::UnsupportedHashType(fs_meta.hash_type as u8));
        }
        if !matches!(fs_meta.encryption_type, NcaEncryptionType::None | NcaEncryptionType::AesCtr)
            || fs_meta.metadata_hash_type != NcaMetadataHashType::None
            || !fs_meta.has_patch_layer
            || fs_meta.has_sparse_layer
            || fs_meta.has_compression_layer
        {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }
        if !original_indirectable_storage.is_stable() || !patch_section_plaintext.is_stable() {
            return Err(NcaRomFsError::SourceChanged);
        }

        let patch_info = crate::bktr::BktrPatchInfo::parse_from_fs_header(
            fs_header,
            patch_section_plaintext.len(),
        ).map_err(NcaRomFsError::Bktr)?;
        let indirect_info = patch_info.indirect.ok_or(NcaRomFsError::UnsupportedStorageTransform)?;
        if patch_info.aes_ctr_ex.is_some() {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }

        let mapped = crate::bktr::BktrIndirectStorage::open(
            original_indirectable_storage,
            patch_section_plaintext,
            indirect_info,
        ).map_err(NcaRomFsError::Bktr)?;
        if mapped.index().start_offset() != 0 || mapped.len() == 0 {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }
        let virtual_section_size = mapped.len();
        let (_, ivfc) = parse_ivfc_meta_info_internal(fs_header, virtual_section_size, true)?;
        Ok(Self {
            section: Arc::new(mapped),
            ivfc,
        })
    }

    fn data_level_index(&self) -> usize {
        self.ivfc.max_layers - 2
    }

    fn read_verified_block(
        &self,
        level_index: usize,
        block_index: u64,
        out_block: &mut Vec<u8>,
    ) -> Result<(), RomFsError> {
        let level = self.ivfc.levels[level_index];
        let block_start = block_index
            .checked_mul(level.block_size)
            .ok_or(RomFsError::ArithmeticOverflow)?;
        if block_start >= level.size {
            return Err(RomFsError::OutOfBounds);
        }
        let block_len = level.block_size as usize;
        out_block.clear();
        out_block
            .try_reserve_exact(block_len)
            .map_err(|_| RomFsError::SourceIo)?;
        out_block.resize(block_len, 0);

        let avail = level.size - block_start;
        let to_read = avail.min(level.block_size) as usize;
        let sec_off = level
            .offset
            .checked_add(block_start)
            .ok_or(RomFsError::ArithmeticOverflow)?;
        self.section
            .read_exact_at(sec_off, &mut out_block[..to_read], self.section.len())
            .map_err(|_| RomFsError::SourceIo)?;

        // Match read-only IntegrityVerificationStorage::CalcBlockHash: SHA-256 of
        // the full zero-padded block with no salt.
        let actual_hash = sha256::digest(out_block);
        let expected_hash = if level_index == 0 {
            self.ivfc.master_hash
        } else {
            let parent_idx = level_index - 1;
            let parent = self.ivfc.levels[parent_idx];
            let hash_off = block_index
                .checked_mul(IVFC_HASH_SIZE as u64)
                .ok_or(RomFsError::ArithmeticOverflow)?;
            let hash_end = hash_off
                .checked_add(IVFC_HASH_SIZE as u64)
                .ok_or(RomFsError::ArithmeticOverflow)?;
            if hash_end > parent.size {
                return Err(RomFsError::OutOfBounds);
            }
            let parent_block_idx = hash_off >> parent.block_order;
            let parent_in_block = (hash_off & (parent.block_size - 1)) as usize;
            let mut parent_buf = Vec::new();
            self.read_verified_block(parent_idx, parent_block_idx, &mut parent_buf)?;
            let mut expected = [0u8; IVFC_HASH_SIZE];
            expected.copy_from_slice(&parent_buf[parent_in_block..parent_in_block + IVFC_HASH_SIZE]);
            expected
        };

        if actual_hash != expected_hash {
            out_block.zeroize();
            return Err(RomFsError::SourceIo);
        }
        Ok(())
    }
}

impl RomFsSource for NcaRomFsSource {
    fn total_len(&self) -> u64 {
        self.ivfc.levels[self.data_level_index()].size
    }

    fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<(), RomFsError> {
        if out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RomFsError::ReadTooLarge);
        }
        let total = self.total_len();
        let req = u64::try_from(out.len()).map_err(|_| RomFsError::OutOfBounds)?;
        if offset > total || req > total - offset {
            return Err(RomFsError::OutOfBounds);
        }
        if out.is_empty() {
            return Ok(());
        }

        let data_idx = self.data_level_index();
        let block_size = self.ivfc.levels[data_idx].block_size;
        let block_order = self.ivfc.levels[data_idx].block_order;
        // read_verified_block retains each parent IVFC block while verifying
        // the child. Charge the full peak scratch footprint to a temporary
        // System -> Application loan; RAII returns it on every exit.
        let scratch_loan_bytes = self.ivfc.levels[..=data_idx]
            .iter()
            .try_fold(0u64, |total, level| total.checked_add(level.block_size))
            .ok_or(RomFsError::ArithmeticOverflow)?;
        if scratch_loan_bytes == 0
            || scratch_loan_bytes > crate::memory_pools::TEMPORARY_BORROW_LIMIT_BYTES
        {
            return Err(RomFsError::ReadTooLarge);
        }
        let _temporary_scratch_loan = crate::memory_pools::borrow_active_memory_pool(
            crate::memory_pools::MemoryPoolKind::System,
            crate::memory_pools::MemoryPoolKind::Application,
            scratch_loan_bytes,
        ).map_err(|_| RomFsError::SourceIo)?;
        let mut scratch = Vec::new();
        let mut done = 0usize;
        while done < out.len() {
            let cur_off = offset + done as u64;
            let block_idx = cur_off >> block_order;
            let in_block = (cur_off & (block_size - 1)) as usize;
            self.read_verified_block(data_idx, block_idx, &mut scratch)?;
            let copy_len = (out.len() - done).min(scratch.len() - in_block);
            out[done..done + copy_len].copy_from_slice(&scratch[in_block..in_block + copy_len]);
            done += copy_len;
        }
        Ok(())
    }
}

fn unwrap_ctr_key(
    decrypted: &DecryptedNcaHeader,
    package: Option<&Pfs0Archive<'_>>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
) -> Result<SecretKey16, NcaRomFsError> {
    if decrypted.metadata.has_rights_id != 0 {
        resolve_package_title_key_with_source(
            package,
            &decrypted.metadata.rights_id,
            prod_keys_contents,
            title_keys_contents,
        )
        .map(|(key, _)| key)
        .map_err(|err| match err {
            crate::nca_filesystem::NcaFilesystemOpenError::RightsIdRequiresTitleKey => {
                NcaRomFsError::RightsIdRequiresTitleKey
            }
            _ => NcaRomFsError::TitleKeyLookup,
        })
    } else {
        // Match Atmosphère pkg1 generation mapping: max(user_generation - 1, 0).
        let key_area_key_slot = decrypted.metadata.proper_key_generation.saturating_sub(1);
        let kek = parse_key_area_access_key_safe(
            prod_keys_contents,
            decrypted.metadata.key_index,
            key_area_key_slot,
        )
        .map_err(NcaRomFsError::KeyAreaKeyParse)?;
        let enc_key_area = decrypted
            .plaintext
            .get(0x300..0x400)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        decrypt_aes_ctr_key(enc_key_area, kek.as_bytes()).map_err(NcaRomFsError::KeyAreaUnwrap)
    }
}

/// Open the Program NCA's `NcaFsType::RomFs` section (if present) directly over
/// an owned thread-safe PFS0/NSP archive source.
///
/// Returns `Ok(None)` only when the authenticated Program NCA has no RomFS
/// section; corrupt headers, unsupported transforms, or missing title keys fail
/// closed.
pub fn open_program_nca_romfs_from_owned_pfs0(
    source: Arc<dyn ReadAt + Send + Sync>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
) -> Result<Option<Arc<dyn RomFsSource>>, NcaRomFsError> {
    let archive = Pfs0Archive::parse(source.as_ref()).map_err(|_| NcaRomFsError::SourceChanged)?;
    open_program_nca_romfs_from_owned_package(
        source.clone(), &archive, cnmt, catalog, prod_keys_contents, title_keys_contents, program_id_offset,
    )
}

/// Open the Program NCA RomFS using a prevalidated package view. This also
/// supports XCI secure HFS0 entries projected into Pfs0Archive without copying.
/// Open any CNMT-addressed content NCA's RomFS after validating the selected
/// CNMT record, package catalog identity, NCA header Sign1 and IVFC tree.
///
/// The caller supplies both the CNMT record type and NCA main-header type
/// explicitly because their numeric enumerations differ. This is used for
/// Program, Control and eligible Data NCAs. BKTR, sparse and compressed NCA
/// storage transforms are rejected by the IVFC parser; this API never treats a
/// patch NCA as a plain RomFS image.
pub fn open_cnmt_content_romfs_from_owned_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    content_id: &[u8; 16],
    expected_cnmt_content_type: u8,
    expected_nca_content_type: u8,
) -> Result<Option<Arc<dyn RomFsSource>>, NcaRomFsError> {
    let summary = cnmt.summary();
    if summary.trailing_digest_present != 1 {
        return Err(NcaRomFsError::MissingProgramRecord);
    }
    let mut selected = None;
    for (index, record) in cnmt.content_records().iter().enumerate() {
        if &record.content_id != content_id { continue; }
        if selected.is_some() {
            return Err(NcaRomFsError::ProgramNotFoundInPackage);
        }
        if record.content_type != expected_cnmt_content_type {
            return Err(NcaRomFsError::UnsupportedFsType);
        }
        selected = Some((index, record));
    }
    let (record_index, record) = selected.ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    let catalog_entry = catalog
        .find_content(content_id)
        .ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    if catalog_entry.record_index != record_index
        || catalog_entry.size != record.size
        || catalog_entry.expected_hash != record.hash
    {
        return Err(NcaRomFsError::ProgramNotFoundInPackage);
    }

    let pfs0_entry = archive.entries().get(catalog_entry.package_entry_index)
        .ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    let (nca_abs_offset, pfs0_size) = archive.entry_absolute_range(&pfs0_entry.name)
        .map_err(|_| NcaRomFsError::ProgramNotFoundInPackage)?;
    let nca = OwnedRangeReadAt::new(source, nca_abs_offset, pfs0_size)?;

    let header_key = parse_header_key_safe(prod_keys_contents)
        .map_err(NcaRomFsError::HeaderKeyParse)?;
    let mut enc_hdr = [0u8; NCA_HEADER_REGION_SIZE];
    nca.read_exact_at(0, &mut enc_hdr, nca.len()).map_err(NcaRomFsError::HeaderRead)?;
    let dec_res = decrypt_nca_header_region(&enc_hdr, header_key.as_bytes(), nca.len());
    enc_hdr.zeroize();
    let decrypted = dec_res.map_err(NcaRomFsError::HeaderCrypto)?;
    verify_production_nca_header_sign1(&decrypted.plaintext[..0x400])
        .map_err(NcaRomFsError::HeaderSign1)?;
    if decrypted.metadata.content_type != expected_nca_content_type {
        return Err(NcaRomFsError::UnsupportedFsType);
    }

    for fs_idx in 0..decrypted.metadata.file_systems.len() {
        let info = decrypted.metadata.file_systems[fs_idx];
        if info.start_sector == 0 || info.end_sector <= info.start_sector { continue; }
        let h_start = SECTION_HEADER_OFFSET + fs_idx * SECTION_HEADER_SIZE;
        let h_end = h_start + SECTION_HEADER_SIZE;
        let fs_header = &decrypted.plaintext[h_start..h_end];
        let fs_meta = parse_romfs_fs_header_fields(fs_header)?;
        if fs_meta.fs_type != NcaFsType::RomFs { continue; }
        let section_offset = u64::from(info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let section_size = u64::from(info.end_sector - info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let ctr_key = match fs_meta.encryption_type {
            NcaEncryptionType::None => None,
            NcaEncryptionType::AesCtr => Some((
                unwrap_ctr_key(&decrypted, Some(archive), prod_keys_contents, title_keys_contents)?,
                fs_meta.aes_ctr_upper_iv,
            )),
            other => return Err(NcaRomFsError::UnsupportedEncryption(other as u8)),
        };
        let romfs = NcaRomFsSource::open_section(nca, fs_header, section_offset, section_size, ctr_key)?;
        return Ok(Some(Arc::new(romfs)));
    }
    Ok(None)
}

/// Resolve one NCA content record through the authenticated CNMT/catalog,
/// read its bounded NCA entry, decrypt the main header and verify production
/// Sign1. Payload bytes are not trusted merely because they matched a filename.
fn open_authenticated_cnmt_content_nca(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    content_id: &[u8; 16],
    expected_cnmt_content_type: u8,
    expected_nca_content_type: u8,
) -> Result<(OwnedRangeReadAt, DecryptedNcaHeader), NcaRomFsError> {
    if cnmt.summary().trailing_digest_present != 1 {
        return Err(NcaRomFsError::MissingProgramRecord);
    }
    let mut selected = None;
    for (index, record) in cnmt.content_records().iter().enumerate() {
        if &record.content_id != content_id { continue; }
        if selected.is_some() {
            return Err(NcaRomFsError::ProgramNotFoundInPackage);
        }
        if record.content_type != expected_cnmt_content_type {
            return Err(NcaRomFsError::UnsupportedFsType);
        }
        selected = Some((index, record));
    }
    let (record_index, record) =
        selected.ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    let catalog_entry = catalog.find_content(content_id)
        .ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    if catalog_entry.record_index != record_index
        || catalog_entry.size != record.size
        || catalog_entry.expected_hash != record.hash
    {
        return Err(NcaRomFsError::ProgramNotFoundInPackage);
    }
    let package_entry = archive.entries().get(catalog_entry.package_entry_index)
        .ok_or(NcaRomFsError::ProgramNotFoundInPackage)?;
    let (absolute_offset, entry_size) = archive.entry_absolute_range(&package_entry.name)
        .map_err(|_| NcaRomFsError::ProgramNotFoundInPackage)?;
    let nca = OwnedRangeReadAt::new(source, absolute_offset, entry_size)?;

    let header_key = parse_header_key_safe(prod_keys_contents)
        .map_err(NcaRomFsError::HeaderKeyParse)?;
    let mut encrypted_header = [0u8; NCA_HEADER_REGION_SIZE];
    nca.read_exact_at(0, &mut encrypted_header, nca.len())
        .map_err(NcaRomFsError::HeaderRead)?;
    let decrypted_result =
        decrypt_nca_header_region(&encrypted_header, header_key.as_bytes(), nca.len());
    encrypted_header.zeroize();
    let decrypted = decrypted_result.map_err(NcaRomFsError::HeaderCrypto)?;
    verify_production_nca_header_sign1(&decrypted.plaintext[..0x400])
        .map_err(NcaRomFsError::HeaderSign1)?;
    if decrypted.metadata.content_type != expected_nca_content_type {
        return Err(NcaRomFsError::UnsupportedFsType);
    }
    Ok((nca, decrypted))
}

/// Open the base Program RomFS section as an authenticated, decrypted raw
/// section view for BKTR storage index 0. This source is not independently
/// mountable: its bytes become trusted only when the update's IVFC tree is
/// verified over the post-relocation virtual image.
pub fn open_cnmt_program_raw_romfs_section_from_owned_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
) -> Result<Arc<dyn ReadAt + Send + Sync>, NcaRomFsError> {
    let record = select_program_record(cnmt, program_id_offset)
        .map_err(|_| NcaRomFsError::MissingProgramRecord)?;
    let (nca, decrypted) = open_authenticated_cnmt_content_nca(
        source,
        archive,
        cnmt,
        catalog,
        prod_keys_contents,
        &record.content_id,
        crate::title_program_loader::CNMT_CONTENT_TYPE_PROGRAM,
        NCA_CONTENT_TYPE_PROGRAM,
    )?;

    for fs_index in 0..decrypted.metadata.file_systems.len() {
        let info = decrypted.metadata.file_systems[fs_index];
        if info.start_sector == 0 || info.end_sector <= info.start_sector { continue; }
        let header_start = SECTION_HEADER_OFFSET + fs_index * SECTION_HEADER_SIZE;
        let fs_header = &decrypted.plaintext[header_start..header_start + SECTION_HEADER_SIZE];
        let fs_meta = parse_romfs_fs_header_fields(fs_header)?;
        if fs_meta.fs_type != NcaFsType::RomFs { continue; }
        if fs_meta.has_patch_layer || fs_meta.has_sparse_layer || fs_meta.has_compression_layer {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }
        let section_offset = u64::from(info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let section_size = u64::from(info.end_sector - info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let ctr_key = match fs_meta.encryption_type {
            NcaEncryptionType::None => None,
            NcaEncryptionType::AesCtr => Some((
                unwrap_ctr_key(&decrypted, Some(archive), prod_keys_contents, title_keys_contents)?,
                fs_meta.aes_ctr_upper_iv,
            )),
            other => return Err(NcaRomFsError::UnsupportedEncryption(other as u8)),
        };
        let raw = OwnedSectionReader { nca, section_offset, section_size, ctr_key };
        if !raw.is_stable() {
            return Err(NcaRomFsError::SourceChanged);
        }
        return Ok(Arc::new(raw));
    }
    Err(NcaRomFsError::UnsupportedFsType)
}

/// Mount a verified Update Program NCA over the original Program section via
/// Atmosphère-compatible BKTR indirect relocation, then verify IVFC against
/// the virtual relocated image. The caller must supply the base section view
/// returned by open_cnmt_program_raw_romfs_section_from_owned_package.
/// AES-CTR-EX, sparse, compression and patch-meta-hash layouts fail closed.
pub fn open_cnmt_bktr_update_romfs_from_owned_package(
    update_source: Arc<dyn ReadAt + Send + Sync>,
    update_archive: &Pfs0Archive<'_>,
    update_cnmt: &VerifiedCnmt,
    update_catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    original_indirectable_storage: Arc<dyn ReadAt + Send + Sync>,
) -> Result<Arc<dyn RomFsSource>, NcaRomFsError> {
    let record = select_program_record(update_cnmt, program_id_offset)
        .map_err(|_| NcaRomFsError::MissingProgramRecord)?;
    let (nca, decrypted) = open_authenticated_cnmt_content_nca(
        update_source,
        update_archive,
        update_cnmt,
        update_catalog,
        prod_keys_contents,
        &record.content_id,
        crate::title_program_loader::CNMT_CONTENT_TYPE_PROGRAM,
        NCA_CONTENT_TYPE_PROGRAM,
    )?;

    for fs_index in 0..decrypted.metadata.file_systems.len() {
        let info = decrypted.metadata.file_systems[fs_index];
        if info.start_sector == 0 || info.end_sector <= info.start_sector { continue; }
        let header_start = SECTION_HEADER_OFFSET + fs_index * SECTION_HEADER_SIZE;
        let fs_header: [u8; SECTION_HEADER_SIZE] = decrypted.plaintext
            [header_start..header_start + SECTION_HEADER_SIZE]
            .try_into()
            .map_err(|_| NcaRomFsError::SectionRangeInvalid)?;
        let fs_meta = parse_romfs_fs_header_fields(&fs_header)?;
        if fs_meta.fs_type != NcaFsType::RomFs { continue; }
        if !fs_meta.has_patch_layer || fs_meta.has_sparse_layer || fs_meta.has_compression_layer {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }
        if fs_meta.metadata_hash_type != NcaMetadataHashType::None {
            return Err(NcaRomFsError::UnsupportedStorageTransform);
        }
        let section_offset = u64::from(info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let section_size = u64::from(info.end_sector - info.start_sector)
            .checked_mul(NCA_SECTOR_SIZE)
            .ok_or(NcaRomFsError::SectionRangeInvalid)?;
        let ctr_key = match fs_meta.encryption_type {
            NcaEncryptionType::None => None,
            NcaEncryptionType::AesCtr => Some((
                unwrap_ctr_key(&decrypted, Some(update_archive), prod_keys_contents, title_keys_contents)?,
                fs_meta.aes_ctr_upper_iv,
            )),
            other => return Err(NcaRomFsError::UnsupportedEncryption(other as u8)),
        };
        let patch_section: Arc<dyn ReadAt + Send + Sync> = Arc::new(OwnedSectionReader {
            nca,
            section_offset,
            section_size,
            ctr_key,
        });
        let mounted = NcaRomFsSource::open_bktr_update_section(
            original_indirectable_storage,
            patch_section,
            &fs_header,
        )?;
        return Ok(Arc::new(mounted));
    }
    Err(NcaRomFsError::UnsupportedFsType)
}

/// Open one verified DLC Data NCA's RomFS as a separate AOC namespace
/// source. The DLC Application ID is checked against the authenticated base
/// Application ID. The caller supplies the AOC index assigned by its verified
/// add-on-content catalog; no index is inferred from a filename.
pub fn open_verified_dlc_data_romfs_from_owned_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    dlc_cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    expected_base_title_id: u64,
    content_id: &[u8; 16],
) -> Result<Option<Arc<dyn RomFsSource>>, NcaRomFsError> {
    let title_id = dlc_cnmt.summary().title_id;
    if expected_base_title_id == 0
        || expected_base_title_id & 0x1fff != 0
        || title_id & !0x1fff != expected_base_title_id
        || title_id & 0x1fff < 0x1000
        || dlc_cnmt.summary().trailing_digest_present != 1
    {
        return Err(NcaRomFsError::InvalidDlcTitleIdentity);
    }
    open_cnmt_content_romfs_from_owned_package(
        source,
        archive,
        dlc_cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        content_id,
        CNMT_CONTENT_TYPE_DATA,
        NCA_CONTENT_TYPE_DATA,
    )
}

/// Open the Program NCA RomFS using its authenticated CNMT record.
pub fn open_program_nca_romfs_from_owned_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
) -> Result<Option<Arc<dyn RomFsSource>>, NcaRomFsError> {
    let record = select_program_record(cnmt, program_id_offset)
        .map_err(|_| NcaRomFsError::MissingProgramRecord)?;
    open_cnmt_content_romfs_from_owned_package(
        source,
        archive,
        cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        &record.content_id,
        crate::title_program_loader::CNMT_CONTENT_TYPE_PROGRAM,
        NCA_CONTENT_TYPE_PROGRAM,
    )
}

pub const fn abi_self_check() -> bool {
    IVFC_HASH_SIZE == 32
        && IVFC_SUPPORTED_VERSION == 0x0002_0000
        && (1u64 << IVFC_MAX_BLOCK_ORDER) == MAX_ROMFS_READ_BYTES as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::romfs::{build_test_romfs, RomFsEntryType, RomFsReader};

    struct VecReadAt(Vec<u8>);

    impl ReadAt for VecReadAt {
        fn len(&self) -> u64 {
            self.0.len() as u64
        }

        fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
            let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
            let end = start
                .checked_add(output.len())
                .ok_or(SourceReadError::OutOfBounds)?;
            let slice = self.0.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
            output.copy_from_slice(slice);
            Ok(())
        }
    }

    fn build_two_level_ivfc_section(romfs_payload: &[u8]) -> ([u8; SECTION_HEADER_SIZE], Vec<u8>) {
        // 3-layer IVFC (master -> level 0 hash table -> level 1 data).
        let block_order = 8u32; // 256-byte blocks
        let block_size = 1usize << block_order;
        let data_padded_len = (romfs_payload.len() + block_size - 1) & !(block_size - 1);
        let mut data_buf = vec![0u8; data_padded_len];
        data_buf[..romfs_payload.len()].copy_from_slice(romfs_payload);

        let num_data_blocks = data_padded_len / block_size;
        let mut l0_buf = vec![0u8; block_size];
        for i in 0..num_data_blocks {
            let h = sha256::digest(&data_buf[i * block_size..(i + 1) * block_size]);
            l0_buf[i * 32..(i + 1) * 32].copy_from_slice(&h);
        }
        let l0_size = (num_data_blocks * 32) as u64;
        let master_hash = sha256::digest(&l0_buf);

        let mut section = Vec::new();
        section.extend_from_slice(&l0_buf);
        section.extend_from_slice(&data_buf);

        let mut fs_hdr = [0u8; SECTION_HEADER_SIZE];
        fs_hdr[0..2].copy_from_slice(&2u16.to_le_bytes()); // version
        fs_hdr[2] = NcaFsType::RomFs as u8;
        fs_hdr[3] = NcaHashType::HierarchicalIntegrity as u8;
        fs_hdr[4] = NcaEncryptionType::None as u8;
        fs_hdr[5] = NcaMetadataHashType::None as u8;
        fs_hdr[IVFC_META_OFFSET..IVFC_META_OFFSET + 4].copy_from_slice(&IVFC_MAGIC);
        fs_hdr[IVFC_META_OFFSET + 4..IVFC_META_OFFSET + 8]
            .copy_from_slice(&IVFC_SUPPORTED_VERSION.to_le_bytes());
        fs_hdr[IVFC_META_OFFSET + 8..IVFC_META_OFFSET + 12]
            .copy_from_slice(&IVFC_MASTER_HASH_SIZE.to_le_bytes());
        fs_hdr[IVFC_META_OFFSET + 12..IVFC_META_OFFSET + 16].copy_from_slice(&3u32.to_le_bytes());

        // level 0: hashes over level 1
        let l0_base = IVFC_LEVEL_INFO_OFFSET;
        fs_hdr[l0_base..l0_base + 8].copy_from_slice(&0i64.to_le_bytes());
        fs_hdr[l0_base + 8..l0_base + 16].copy_from_slice(&(l0_size as i64).to_le_bytes());
        fs_hdr[l0_base + 16..l0_base + 20].copy_from_slice(&(block_order as i32).to_le_bytes());
        // level 1: actual RomFS bytes
        let l1_base = IVFC_LEVEL_INFO_OFFSET + IVFC_LEVEL_INFO_STRIDE;
        fs_hdr[l1_base..l1_base + 8].copy_from_slice(&(block_size as i64).to_le_bytes());
        fs_hdr[l1_base + 8..l1_base + 16]
            .copy_from_slice(&(romfs_payload.len() as i64).to_le_bytes());
        fs_hdr[l1_base + 16..l1_base + 20].copy_from_slice(&(block_order as i32).to_le_bytes());
        fs_hdr[IVFC_MASTER_HASH_OFFSET..IVFC_MASTER_HASH_OFFSET + 32].copy_from_slice(&master_hash);
        (fs_hdr, section)
    }


    fn make_single_entry_bktr_table(
        patch_data: &[u8],
        storage_index: i32,
    ) -> (Vec<u8>, crate::bktr::BktrBucketInfo) {
        use crate::bktr::{
            BktrBucketHeader, BktrBucketInfo, BKTR_MAGIC, BKTR_NODE_SIZE,
        };
        let table_size = BKTR_NODE_SIZE * 2;
        let table_offset = patch_data.len();
        let mut patch_section = vec![0u8; table_offset + table_size];
        patch_section[..patch_data.len()].copy_from_slice(patch_data);

        // L1 node: one entry set, spanning the complete virtual RomFS section.
        patch_section[table_offset..table_offset + 4].copy_from_slice(&0i32.to_le_bytes());
        patch_section[table_offset + 4..table_offset + 8].copy_from_slice(&1i32.to_le_bytes());
        patch_section[table_offset + 8..table_offset + 16]
            .copy_from_slice(&(patch_data.len() as i64).to_le_bytes());
        patch_section[table_offset + 16..table_offset + 24].copy_from_slice(&0i64.to_le_bytes());

        // Entry set: one relocation starting at virtual offset zero.
        let set = table_offset + BKTR_NODE_SIZE;
        patch_section[set..set + 4].copy_from_slice(&0i32.to_le_bytes());
        patch_section[set + 4..set + 8].copy_from_slice(&1i32.to_le_bytes());
        patch_section[set + 8..set + 16]
            .copy_from_slice(&(patch_data.len() as i64).to_le_bytes());
        patch_section[set + 16..set + 24].copy_from_slice(&0i64.to_le_bytes());
        patch_section[set + 24..set + 32].copy_from_slice(&0i64.to_le_bytes());
        patch_section[set + 32..set + 36].copy_from_slice(&storage_index.to_le_bytes());

        let info = BktrBucketInfo {
            offset: table_offset as u64,
            size: table_size as u64,
            header: BktrBucketHeader {
                magic: BKTR_MAGIC,
                version: 1,
                entry_count: 1,
                reserved: 0,
            },
        };
        (patch_section, info)
    }

    #[test]
    fn verifies_bktr_relocated_update_romfs_after_mapping() {
        let romfs_raw = build_test_romfs(&[("updated.bin", b"bktr-update-romfs")]);
        let (mut fs_header, patch_data) = build_two_level_ivfc_section(&romfs_raw);
        // PatchInfo: an indirect table at the end of the patch section. The
        // BucketTree header is embedded in NcaPatchInfo at 0x100.
        let (patch_section, info) = make_single_entry_bktr_table(&patch_data, 1);
        fs_header[0x100..0x108].copy_from_slice(&(info.offset as i64).to_le_bytes());
        fs_header[0x108..0x110].copy_from_slice(&(info.size as i64).to_le_bytes());
        fs_header[0x110..0x114].copy_from_slice(&info.header.magic.to_le_bytes());
        fs_header[0x114..0x118].copy_from_slice(&info.header.version.to_le_bytes());
        fs_header[0x118..0x11c].copy_from_slice(&(info.header.entry_count as i32).to_le_bytes());

        let original: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(vec![0u8; patch_data.len()]));
        let patch: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(patch_section));
        let source = Arc::new(
            NcaRomFsSource::open_bktr_update_section(original, patch, &fs_header).unwrap()
        );
        let reader = RomFsReader::open(source).unwrap();
        let handle = reader.open_file("/updated.bin").unwrap();
        let mut bytes = vec![0u8; handle.byte_len as usize];
        assert_eq!(reader.read_file_at(handle, 0, &mut bytes).unwrap(), bytes.len());
        assert_eq!(bytes, b"bktr-update-romfs");
    }

    #[test]
    fn rejects_bktr_update_with_invalid_relocation_storage_index() {
        let romfs_raw = build_test_romfs(&[("updated.bin", b"update")]);
        let (mut fs_header, patch_data) = build_two_level_ivfc_section(&romfs_raw);
        let (patch_section, info) = make_single_entry_bktr_table(&patch_data, 2);
        fs_header[0x100..0x108].copy_from_slice(&(info.offset as i64).to_le_bytes());
        fs_header[0x108..0x110].copy_from_slice(&(info.size as i64).to_le_bytes());
        fs_header[0x110..0x114].copy_from_slice(&info.header.magic.to_le_bytes());
        fs_header[0x114..0x118].copy_from_slice(&info.header.version.to_le_bytes());
        fs_header[0x118..0x11c].copy_from_slice(&(info.header.entry_count as i32).to_le_bytes());

        let original: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(vec![0u8; patch_data.len()]));
        let patch: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(patch_section));
        assert!(matches!(
            NcaRomFsSource::open_bktr_update_section(original, patch, &fs_header),
            Err(NcaRomFsError::Bktr(crate::bktr::BktrError::InvalidStorageIndex))
        ));
    }

    #[test]
    fn verifies_ivfc_romfs_and_detects_corruption() {
        let romfs_raw = build_test_romfs(&[("asset.bin", b"Peanuts-A059-RomFS-IVFC")]);
        let (fs_hdr, section) = build_two_level_ivfc_section(&romfs_raw);
        let mut nca_img = vec![0u8; NCA_HEADER_REGION_SIZE];
        nca_img.extend_from_slice(&section);

        let backing: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(nca_img.clone()));
        let range = OwnedRangeReadAt::new(backing, 0, nca_img.len() as u64).unwrap();
        let src = Arc::new(
            NcaRomFsSource::open_section(
                range,
                &fs_hdr,
                NCA_HEADER_REGION_SIZE as u64,
                section.len() as u64,
                None,
            )
            .unwrap(),
        );
        let reader = RomFsReader::open(src).unwrap();
        assert_eq!(
            reader.entry_type("/asset.bin").unwrap(),
            RomFsEntryType::File
        );
        let fh = reader.open_file("/asset.bin").unwrap();
        let mut out = vec![0u8; fh.byte_len as usize];
        assert_eq!(reader.read_file_at(fh, 0, &mut out).unwrap(), out.len());
        assert_eq!(&out, b"Peanuts-A059-RomFS-IVFC");

        // Corrupt 1 byte inside the logical data layer (not trailing block padding)
        // and verify positional read fails closed.
        let mut bad_img = nca_img;
        let last_data = NCA_HEADER_REGION_SIZE + 256 + romfs_raw.len() - 1;
        bad_img[last_data] ^= 0xFF;
        let bad_backing: Arc<dyn ReadAt + Send + Sync> = Arc::new(VecReadAt(bad_img.clone()));
        let bad_range = OwnedRangeReadAt::new(bad_backing, 0, bad_img.len() as u64).unwrap();
        let bad_src = NcaRomFsSource::open_section(
            bad_range,
            &fs_hdr,
            NCA_HEADER_REGION_SIZE as u64,
            section.len() as u64,
            None,
        )
        .unwrap();
        let mut probe = [0u8; 4];
        assert_eq!(
            bad_src.read_at(bad_src.total_len() - 4, &mut probe),
            Err(RomFsError::SourceIo)
        );
    }
}
