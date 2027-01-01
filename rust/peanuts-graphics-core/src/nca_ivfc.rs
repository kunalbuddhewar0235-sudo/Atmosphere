//! Streaming verifier for the six-level NCA RomFS IVFC tree.
//!
//! Every level is checked against the prior level's SHA-256 table; Level 0 is
//! checked against the master hash in the NCA filesystem header. The final
//! result is a capability describing the authenticated leaf RomFS range.
//! No hash table or complete RomFS image is materialized.

use crate::{
    package::{ReadAt, SourceReadError},
    sha256::digest,
};

pub const IVFC_HEADER_OFFSET: usize = 0x08;
pub const IVFC_HEADER_SIZE: usize = 0xE0;
pub const IVFC_LEVEL_COUNT: usize = 6;
pub const IVFC_MASTER_HASH_BYTES: usize = 32;
pub const IVFC_LEVEL_HEADER_SIZE: usize = 0x18;
pub const IVFC_MAXIMUM_BLOCK_BYTES: u32 = 1024 * 1024;
pub const IVFC_MINIMUM_BLOCK_BYTES: u32 = 32;
pub const IVFC_EXPECTED_ID: u32 = 0x0002_0000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NcaIvfcError {
    SourceChanged,
    HeaderTooSmall,
    InvalidMagic,
    UnsupportedVersion(u32),
    InvalidMasterHashSize(u32),
    InvalidLevelCount(u32),
    InvalidBlockSize { level: usize, log2: u32 },
    InvalidLevelRange { level: usize },
    OverlappingLevels,
    HashTableTooSmall { level: usize, required: u64, available: u64 },
    AllocationFailure,
    SourceRead(SourceReadError),
    HashMismatch { level: usize, block: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IvfcLevel {
    pub logical_offset: u64,
    pub hash_data_size: u64,
    pub block_size: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VerifiedIvfcLevel {
    offset: u64,
    size: u64,
}

impl VerifiedIvfcLevel {
    pub fn offset(&self) -> u64 { self.offset }
    pub fn size(&self) -> u64 { self.size }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NcaIvfcVerification {
    pub level_count: usize,
    pub verified_blocks_per_level: [u64; IVFC_LEVEL_COUNT],
    pub leaf: VerifiedIvfcLevel,
}

fn read_u32(header: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([header[offset], header[offset + 1], header[offset + 2], header[offset + 3]])
}

fn read_u64(header: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        header[offset], header[offset + 1], header[offset + 2], header[offset + 3],
        header[offset + 4], header[offset + 5], header[offset + 6], header[offset + 7],
    ])
}

fn constant_time_equal(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for index in 0..32 { diff |= lhs[index] ^ rhs[index]; }
    diff == 0
}

pub fn parse_ivfc_levels(fs_header: &[u8], source_len: u64) -> Result<([IvfcLevel; IVFC_LEVEL_COUNT], [u8; 32]), NcaIvfcError> {
    if fs_header.len() < IVFC_HEADER_OFFSET + IVFC_HEADER_SIZE {
        return Err(NcaIvfcError::HeaderTooSmall);
    }
    let ivfc = &fs_header[IVFC_HEADER_OFFSET..IVFC_HEADER_OFFSET + IVFC_HEADER_SIZE];
    if &ivfc[0..4] != b"IVFC" {
        return Err(NcaIvfcError::InvalidMagic);
    }
    let version = read_u32(ivfc, 4);
    if version != IVFC_EXPECTED_ID {
        return Err(NcaIvfcError::UnsupportedVersion(version));
    }
    let master_hash_size = read_u32(ivfc, 8);
    if master_hash_size != IVFC_MASTER_HASH_BYTES as u32 {
        return Err(NcaIvfcError::InvalidMasterHashSize(master_hash_size));
    }
    let level_count = read_u32(ivfc, 12);
    if level_count != IVFC_LEVEL_COUNT as u32 {
        return Err(NcaIvfcError::InvalidLevelCount(level_count));
    }

    let mut levels = [IvfcLevel { logical_offset: 0, hash_data_size: 0, block_size: 0 }; IVFC_LEVEL_COUNT];
    let mut ranges = [(0u64, 0u64); IVFC_LEVEL_COUNT];
    for level in 0..IVFC_LEVEL_COUNT {
        let offset = 16usize.checked_add(level.checked_mul(IVFC_LEVEL_HEADER_SIZE).ok_or(NcaIvfcError::HeaderTooSmall)?)
            .ok_or(NcaIvfcError::HeaderTooSmall)?;
        let logical_offset = read_u64(ivfc, offset);
        let hash_data_size = read_u64(ivfc, offset + 8);
        let block_log2 = read_u32(ivfc, offset + 16);
        if !(5..=20).contains(&block_log2) {
            return Err(NcaIvfcError::InvalidBlockSize { level, log2: block_log2 });
        }
        let block_size = 1u32.checked_shl(block_log2)
            .ok_or(NcaIvfcError::InvalidBlockSize { level, log2: block_log2 })?;
        let end = logical_offset.checked_add(hash_data_size)
            .ok_or(NcaIvfcError::InvalidLevelRange { level })?;
        if hash_data_size == 0 || end > source_len {
            return Err(NcaIvfcError::InvalidLevelRange { level });
        }
        levels[level] = IvfcLevel { logical_offset, hash_data_size, block_size };
        ranges[level] = (logical_offset, end);
    }
    ranges.sort_unstable_by_key(|range| (range.0, range.1));
    for pair in ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(NcaIvfcError::OverlappingLevels);
        }
    }
    let mut master_hash = [0u8; 32];
    master_hash.copy_from_slice(&ivfc[0xC0..0xE0]);
    Ok((levels, master_hash))
}

fn block_count(size: u64, block_size: u32) -> Result<u64, NcaIvfcError> {
    let block_size = u64::from(block_size);
    size.checked_div(block_size)
        .and_then(|whole| whole.checked_add(u64::from(size % block_size != 0)))
        .ok_or(NcaIvfcError::InvalidLevelRange { level: IVFC_LEVEL_COUNT - 1 })
}

/// Verifies every hash in the NCA's IVFC tree. The last level is the RomFS
/// filesystem image and is returned only after all preceding hashes match.
pub fn verify_nca_romfs_ivfc(
    fs_header: &[u8],
    section_source: &dyn ReadAt,
) -> Result<NcaIvfcVerification, NcaIvfcError> {
    if !section_source.is_stable() {
        return Err(NcaIvfcError::SourceChanged);
    }
    let source_len = section_source.len();
    let (levels, master_hash) = parse_ivfc_levels(fs_header, source_len)?;

    let mut maximum_block = 0usize;
    for level in levels {
        maximum_block = maximum_block.max(level.block_size as usize);
    }
    let mut block = Vec::new();
    block.try_reserve_exact(maximum_block).map_err(|_| NcaIvfcError::AllocationFailure)?;
    block.resize(maximum_block, 0);

    let mut verified = [0u64; IVFC_LEVEL_COUNT];
    for level_index in 0..IVFC_LEVEL_COUNT {
        let level = levels[level_index];
        let blocks = block_count(level.hash_data_size, level.block_size)
            .map_err(|_| NcaIvfcError::InvalidLevelRange { level: level_index })?;
        let hash_table_offset = if level_index == 0 {
            None
        } else {
            let parent = levels[level_index - 1];
            let required = blocks.checked_mul(32).ok_or(NcaIvfcError::InvalidLevelRange { level: level_index })?;
            if required > parent.hash_data_size {
                return Err(NcaIvfcError::HashTableTooSmall {
                    level: level_index,
                    required,
                    available: parent.hash_data_size,
                });
            }
            Some(parent.logical_offset)
        };

        for block_index in 0..blocks {
            let block_size = level.block_size as usize;
            block[..block_size].fill(0);
            let relative = block_index.checked_mul(u64::from(level.block_size))
                .ok_or(NcaIvfcError::InvalidLevelRange { level: level_index })?;
            let amount = usize::try_from((level.hash_data_size - relative).min(u64::from(level.block_size)))
                .map_err(|_| NcaIvfcError::InvalidLevelRange { level: level_index })?;
            let absolute = level.logical_offset.checked_add(relative)
                .ok_or(NcaIvfcError::InvalidLevelRange { level: level_index })?;
            section_source.read_exact_at(absolute, &mut block[..amount], source_len)
                .map_err(NcaIvfcError::SourceRead)?;
            let actual_hash = digest(&block[..block_size]);

            let expected_hash = if let Some(table_offset) = hash_table_offset {
                let hash_offset = table_offset.checked_add(block_index.checked_mul(32)
                    .ok_or(NcaIvfcError::InvalidLevelRange { level: level_index })?)
                    .ok_or(NcaIvfcError::InvalidLevelRange { level: level_index })?;
                let mut expected = [0u8; 32];
                section_source.read_exact_at(hash_offset, &mut expected, source_len)
                    .map_err(NcaIvfcError::SourceRead)?;
                expected
            } else {
                master_hash
            };

            if !constant_time_equal(&actual_hash, &expected_hash) {
                return Err(NcaIvfcError::HashMismatch { level: level_index, block: block_index });
            }
            verified[level_index] = verified[level_index].saturating_add(1);
        }
    }

    if !section_source.is_stable() || section_source.len() != source_len {
        return Err(NcaIvfcError::SourceChanged);
    }
    let leaf = levels[IVFC_LEVEL_COUNT - 1];
    Ok(NcaIvfcVerification {
        level_count: IVFC_LEVEL_COUNT,
        verified_blocks_per_level: verified,
        leaf: VerifiedIvfcLevel { offset: leaf.logical_offset, size: leaf.hash_data_size },
    })
}

pub fn abi_self_check() -> bool {
    IVFC_HEADER_SIZE == 0xE0
        && IVFC_LEVEL_COUNT == 6
        && core::mem::size_of::<IvfcLevel>() == 24
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn padded_hash(bytes: &[u8], block_size: usize) -> [u8; 32] {
        let mut block = vec![0u8; block_size];
        block[..bytes.len()].copy_from_slice(bytes);
        digest(&block)
    }

    fn valid_fixture() -> ([u8; 0x200], Vec<u8>) {
        let mut fs_header = [0u8; 0x200];
        let mut section = vec![0u8; 0x2000];
        let offsets = [0x200u64, 0x300, 0x400, 0x500, 0x600, 0x800];
        let sizes = [32u64, 32, 32, 32, 32, 0x100];
        let romfs = b"Switch RomFS fixture";
        section[offsets[5] as usize..offsets[5] as usize + romfs.len()].copy_from_slice(romfs);

        let mut content = [0u8; 6][..].to_vec();
        let mut level_hash = padded_hash(&section[offsets[5] as usize..offsets[5] as usize + sizes[5] as usize], 0x1000);
        // Fill each upper level with the hash of the level below it.
        section[offsets[4] as usize..offsets[4] as usize + 32].copy_from_slice(&level_hash);
        for index in (0..4).rev() {
            level_hash = padded_hash(&section[offsets[index + 1] as usize..offsets[index + 1] as usize + sizes[index + 1] as usize], 0x1000);
            section[offsets[index] as usize..offsets[index] as usize + 32].copy_from_slice(&level_hash);
        }
        let master = padded_hash(&section[offsets[0] as usize..offsets[0] as usize + 32], 0x1000);

        fs_header[0x08..0x0c].copy_from_slice(b"IVFC");
        put32(&mut fs_header, 0x0c, IVFC_EXPECTED_ID);
        put32(&mut fs_header, 0x10, 32);
        put32(&mut fs_header, 0x14, 6);
        for index in 0..6 {
            let offset = 0x18 + index * 0x18;
            put64(&mut fs_header, offset, offsets[index]);
            put64(&mut fs_header, offset + 8, sizes[index]);
            put32(&mut fs_header, offset + 16, 12);
        }
        fs_header[0xC8..0xE8].copy_from_slice(&master);
        let _ = &mut content;
        (fs_header, section)
    }

    #[test]
    fn verifies_all_six_ivfc_levels_and_returns_romfs_leaf_range() {
        let (header, section_bytes) = valid_fixture();
        let source = SliceSource::new(&section_bytes);
        let verified = verify_nca_romfs_ivfc(&header, &source).unwrap();
        assert_eq!(verified.level_count, 6);
        assert_eq!(verified.leaf.offset(), 0x800);
        assert_eq!(verified.leaf.size(), 0x100);
        assert_eq!(verified.verified_blocks_per_level, [1; 6]);
    }

    #[test]
    fn rejects_leaf_tampering_and_invalid_level_ranges() {
        let (header, mut section_bytes) = valid_fixture();
        section_bytes[0x800] ^= 0x80;
        let source = SliceSource::new(&section_bytes);
        assert!(matches!(
            verify_nca_romfs_ivfc(&header, &source),
            Err(NcaIvfcError::HashMismatch { level: 5, block: 0 })
        ));

        let mut malformed = header;
        put64(&mut malformed, 0x18, u64::MAX);
        assert!(matches!(
            parse_ivfc_levels(&malformed, 0x2000),
            Err(NcaIvfcError::InvalidLevelRange { level: 0 })
        ));
    }

    #[test]
    fn rejects_truncated_hash_tables_and_bad_levels() {
        let (mut header, section_bytes) = valid_fixture();
        // Level 1 has two hash blocks, but its parent Level 0 table
        // contains only one 32-byte digest slot.
        put64(&mut header, 0x18 + IVFC_LEVEL_HEADER_SIZE as usize + 8, 64);
        put32(&mut header, 0x18 + IVFC_LEVEL_HEADER_SIZE as usize + 16, 5);
        let source = SliceSource::new(&section_bytes);
        assert!(matches!(
            verify_nca_romfs_ivfc(&header, &source),
            Err(NcaIvfcError::HashTableTooSmall { level: 1, .. })
        ));
        put32(&mut header, 0x14, 5);
        assert_eq!(
            parse_ivfc_levels(&header, 0x2000),
            Err(NcaIvfcError::InvalidLevelCount(5))
        );
    }
}
