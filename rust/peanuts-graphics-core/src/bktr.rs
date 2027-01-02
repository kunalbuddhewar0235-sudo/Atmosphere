//! Bounded Switch 1 BKTR Patch RomFS tables and virtual-range composition.
//!
//! The parser consumes decrypted BKTR table bytes supplied by the NCA layer.
//! The virtual reader composes verified base RomFS bytes with patch-physical
//! bytes through the relocation and subsection maps. This module does not
//! decrypt NCA sections or verify the IVFC hierarchy; those remain mandatory
//! prerequisites before a caller may expose the composed RomFS to a title.

use crate::{
    guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation},
    package::{ReadAt, SourceReadError},
};

pub const BKTR_FS_HEADER_SIZE: usize = 0x200;
pub const BKTR_PATCH_INFO_OFFSET: usize = 0x100;
pub const BKTR_IVFC_HEADER_OFFSET: usize = 0x08;
pub const BKTR_IVFC_HEADER_SIZE: usize = 0xE0;
pub const BKTR_TREE_HEADER_SIZE: usize = 0x20;
pub const BKTR_BLOCK_HEADER_SIZE: usize = 0x4000;
pub const BKTR_BUCKET_SIZE: usize = 0x4000;
pub const BKTR_BUCKET_TABLE_SIZE: usize = 0x3FF0;
pub const BKTR_MAXIMUM_BUCKETS: usize = BKTR_BUCKET_TABLE_SIZE / 8;
pub const BKTR_RELOCATION_ENTRY_SIZE: usize = 0x14;
pub const BKTR_SUBSECTION_ENTRY_SIZE: usize = 0x10;
pub const BKTR_MAXIMUM_RELOCATION_ENTRIES_PER_BUCKET: usize =
    BKTR_BUCKET_TABLE_SIZE / BKTR_RELOCATION_ENTRY_SIZE;
pub const BKTR_MAXIMUM_SUBSECTION_ENTRIES_PER_BUCKET: usize =
    BKTR_BUCKET_TABLE_SIZE / BKTR_SUBSECTION_ENTRY_SIZE;
pub const BKTR_MAXIMUM_TOTAL_ENTRIES: usize = 1_000_000;
pub const BKTR_MAXIMUM_IVFC_LEVELS: usize = 6;
const BKTR_MAGIC: u32 = u32::from_le_bytes(*b"BKTR");
const IVFC_MAGIC: u32 = u32::from_le_bytes(*b"IVFC");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrTreeHeader {
    pub offset: u64,
    pub size: u64,
    pub version: u32,
    pub entry_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrIvfcLevel {
    pub logical_offset: u64,
    pub hash_data_size: u64,
    pub block_size_log2: u32,
}

impl BktrIvfcLevel {
    pub fn block_size(self) -> Option<u64> {
        1u64.checked_shl(self.block_size_log2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BktrPatchInfo {
    pub relocation_tree: BktrTreeHeader,
    pub subsection_tree: BktrTreeHeader,
    pub section_ctr: u64,
    pub master_hash_size: u32,
    pub master_hash: [u8; 32],
    pub ivfc_levels: Vec<BktrIvfcLevel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrRelocationEntry {
    pub virtual_offset: u64,
    pub physical_offset: u64,
    pub is_patch: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrSubsectionEntry {
    pub physical_offset: u64,
    pub ctr_value: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrRelocationBucket {
    pub start: u64,
    pub end: u64,
    pub first_entry: usize,
    pub entry_count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrSubsectionBucket {
    pub start: u64,
    pub end: u64,
    pub first_entry: usize,
    pub entry_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BktrError {
    HeaderTooSmall,
    InvalidIvfcHeader,
    InvalidIvfcLevelCount,
    InvalidIvfcLevel,
    InvalidBktrMagic,
    UnsupportedBktrVersion(u32),
    InvalidTreeHeader,
    TreeRegionOutOfBounds,
    TreeRegionsNotAdjacent,
    InvalidBucketCount,
    InvalidBucketTableSize,
    InvalidBucketBoundary,
    InvalidBucketEntryCount,
    InvalidEntryCount,
    EntriesNotSorted,
    FirstEntryNotAtBucketStart,
    InvalidPatchSourceFlag,
    InvalidPatchPhysicalRange,
    InvalidVirtualRange,
    SourceChanged,
    AllocationFailure,
    MemoryPool(GuestMemoryPoolError),
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
        bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7],
    ])
}

fn parse_tree_header(bytes: &[u8], offset: usize) -> Result<BktrTreeHeader, BktrError> {
    let end = offset.checked_add(BKTR_TREE_HEADER_SIZE)
        .ok_or(BktrError::HeaderTooSmall)?;
    let header = bytes.get(offset..end).ok_or(BktrError::HeaderTooSmall)?;
    if read_u32(header, 0x10) != BKTR_MAGIC {
        return Err(BktrError::InvalidBktrMagic);
    }
    let version = read_u32(header, 0x14);
    if version > 1 {
        return Err(BktrError::UnsupportedBktrVersion(version));
    }
    let entry_count = read_u32(header, 0x18);
    let count = usize::try_from(entry_count).map_err(|_| BktrError::InvalidEntryCount)?;
    if count == 0 || count > BKTR_MAXIMUM_TOTAL_ENTRIES {
        return Err(BktrError::InvalidEntryCount);
    }
    Ok(BktrTreeHeader {
        offset: read_u64(header, 0),
        size: read_u64(header, 8),
        version,
        entry_count,
    })
}

fn checked_tree_region(header: BktrTreeHeader, section_size: u64) -> Result<u64, BktrError> {
    let end = header.offset.checked_add(header.size)
        .ok_or(BktrError::TreeRegionOutOfBounds)?;
    if header.size < BKTR_BLOCK_HEADER_SIZE as u64 || end > section_size {
        return Err(BktrError::TreeRegionOutOfBounds);
    }
    Ok(end)
}

impl BktrPatchInfo {
    /// Parse the IVFC and PatchInfo structures from a decrypted 0x200-byte
    /// NCA filesystem header. Tree offsets are relative to the NCA section.
    pub fn parse(fs_header: &[u8], section_size: u64) -> Result<Self, BktrError> {
        if fs_header.len() < BKTR_FS_HEADER_SIZE {
            return Err(BktrError::HeaderTooSmall);
        }
        let ivfc = &fs_header[BKTR_IVFC_HEADER_OFFSET
            ..BKTR_IVFC_HEADER_OFFSET + BKTR_IVFC_HEADER_SIZE];
        if read_u32(ivfc, 0) != IVFC_MAGIC || read_u32(ivfc, 8) != 32 {
            return Err(BktrError::InvalidIvfcHeader);
        }
        let level_count = usize::try_from(read_u32(ivfc, 0x0c))
            .map_err(|_| BktrError::InvalidIvfcLevelCount)?;
        if level_count == 0 || level_count > BKTR_MAXIMUM_IVFC_LEVELS {
            return Err(BktrError::InvalidIvfcLevelCount);
        }

        let mut ivfc_levels = Vec::new();
        ivfc_levels.try_reserve_exact(level_count)
            .map_err(|_| BktrError::AllocationFailure)?;
        for index in 0..level_count {
            let offset = 0x10usize
                .checked_add(index.checked_mul(0x18).ok_or(BktrError::InvalidIvfcLevel)?)
                .ok_or(BktrError::InvalidIvfcLevel)?;
            let logical_offset = read_u64(ivfc, offset);
            let hash_data_size = read_u64(ivfc, offset + 8);
            let block_size_log2 = read_u32(ivfc, offset + 0x10);
            let block_size = 1u64.checked_shl(block_size_log2)
                .ok_or(BktrError::InvalidIvfcLevel)?;
            // BKTR IVFC offsets address the reconstructed virtual RomFS,
            // whose size may exceed this update NCA's patch-physical section.
            // Bound the ranges against the relocation tree's virtual size
            // once that tree has been parsed.
            logical_offset.checked_add(hash_data_size)
                .ok_or(BktrError::InvalidIvfcLevel)?;
            if hash_data_size == 0 || block_size == 0 {
                return Err(BktrError::InvalidIvfcLevel);
            }
            ivfc_levels.push(BktrIvfcLevel {
                logical_offset,
                hash_data_size,
                block_size_log2,
            });
        }

        let relocation_tree = parse_tree_header(fs_header, BKTR_PATCH_INFO_OFFSET)?;
        let subsection_tree = parse_tree_header(
            fs_header,
            BKTR_PATCH_INFO_OFFSET + BKTR_TREE_HEADER_SIZE,
        )?;
        let relocation_end = checked_tree_region(relocation_tree, section_size)?;
        let subsection_end = checked_tree_region(subsection_tree, section_size)?;
        if relocation_end != subsection_tree.offset || subsection_end != section_size {
            return Err(BktrError::TreeRegionsNotAdjacent);
        }

        let mut master_hash = [0u8; 32];
        master_hash.copy_from_slice(&ivfc[0xC0..0xE0]);
        Ok(Self {
            relocation_tree,
            subsection_tree,
            section_ctr: read_u64(fs_header, 0x140),
            master_hash_size: 32,
            master_hash,
            ivfc_levels,
        })
    }

    /// The relocation table begins immediately after the patch-physical data.
    pub fn patch_physical_size(&self) -> u64 {
        self.relocation_tree.offset
    }
}

#[derive(Debug)]
pub struct BktrTreePair {
    virtual_romfs_size: u64,
    patch_physical_size: u64,
    subsection_table_total_size: u64,
    relocation_buckets: Vec<BktrRelocationBucket>,
    relocation_entries: Vec<BktrRelocationEntry>,
    subsection_buckets: Vec<BktrSubsectionBucket>,
    subsection_entries: Vec<BktrSubsectionEntry>,
    _memory_reservation: Option<PoolReservation>,
}

impl BktrTreePair {
    /// Parse plaintext relocation and subsection tree regions. Their byte
    /// lengths must exactly match the sizes declared by the NCA PatchInfo.
    pub fn parse(
        info: &BktrPatchInfo,
        relocation_bytes: &[u8],
        subsection_bytes: &[u8],
    ) -> Result<Self, BktrError> {
        Self::parse_inner(info, relocation_bytes, subsection_bytes, None)
    }

    /// Pool-accounted production counterpart. The reservation is retained for
    /// as long as the parsed tree vectors remain reachable.
    pub fn parse_with_memory_pools(
        info: &BktrPatchInfo,
        relocation_bytes: &[u8],
        subsection_bytes: &[u8],
        memory_pools: &GuestMemoryPools,
    ) -> Result<Self, BktrError> {
        let relocation_size = u64::from(info.relocation_tree.entry_count)
            .checked_mul(core::mem::size_of::<BktrRelocationEntry>() as u64)
            .ok_or(BktrError::AllocationFailure)?;
        let subsection_size = u64::from(info.subsection_tree.entry_count)
            .checked_mul(core::mem::size_of::<BktrSubsectionEntry>() as u64)
            .ok_or(BktrError::AllocationFailure)?;
        let bucket_size = (BKTR_MAXIMUM_BUCKETS as u64)
            .checked_mul((core::mem::size_of::<BktrRelocationBucket>()
                + core::mem::size_of::<BktrSubsectionBucket>()) as u64)
            .ok_or(BktrError::AllocationFailure)?;
        // Each parser builds one temporary u64 bucket-offset vector before
        // flattening bucket entries. Include both vectors in the System lease.
        let offset_vectors_size = (BKTR_MAXIMUM_BUCKETS as u64)
            .checked_mul(2 * core::mem::size_of::<u64>() as u64)
            .ok_or(BktrError::AllocationFailure)?;
        let reserve_bytes = relocation_size.checked_add(subsection_size)
            .and_then(|value| value.checked_add(bucket_size))
            .and_then(|value| value.checked_add(offset_vectors_size))
            .ok_or(BktrError::AllocationFailure)?;
        let reservation = memory_pools.reserve_system_temporary(reserve_bytes)
            .map_err(BktrError::MemoryPool)?;
        Self::parse_inner(info, relocation_bytes, subsection_bytes, Some(reservation))
    }

    fn parse_inner(
        info: &BktrPatchInfo,
        relocation_bytes: &[u8],
        subsection_bytes: &[u8],
        reservation: Option<PoolReservation>,
    ) -> Result<Self, BktrError> {
        let relocation_size = usize::try_from(info.relocation_tree.size)
            .map_err(|_| BktrError::InvalidBucketTableSize)?;
        let subsection_size = usize::try_from(info.subsection_tree.size)
            .map_err(|_| BktrError::InvalidBucketTableSize)?;
        if relocation_bytes.len() != relocation_size || subsection_bytes.len() != subsection_size {
            return Err(BktrError::InvalidBucketTableSize);
        }

        let (virtual_romfs_size, relocation_buckets, relocation_entries) =
            parse_relocation_tree(relocation_bytes, info.relocation_tree.entry_count)?;
        let (subsection_table_total_size, subsection_buckets, subsection_entries) =
            parse_subsection_tree(subsection_bytes, info.subsection_tree.entry_count)?;
        if subsection_table_total_size != info.subsection_tree.offset
            || relocation_entries.is_empty()
            || subsection_entries.is_empty()
        {
            return Err(BktrError::InvalidBucketBoundary);
        }

        // The IVFC levels describe the reconstructed virtual RomFS, not just
        // the bytes stored in the patch NCA. Validate them against that virtual
        // address space only after the relocation map has supplied its size.
        for level in &info.ivfc_levels {
            let end = level.logical_offset.checked_add(level.hash_data_size)
                .ok_or(BktrError::InvalidIvfcLevel)?;
            if end > virtual_romfs_size {
                return Err(BktrError::InvalidIvfcLevel);
            }
        }

        // Every patch-backed relocation must map its complete virtual span
        // inside the patch-physical data region preceding the relocation tree.
        for (index, entry) in relocation_entries.iter().enumerate() {
            if !entry.is_patch {
                continue;
            }
            let virtual_end = relocation_entries.get(index + 1)
                .map_or(virtual_romfs_size, |next| next.virtual_offset);
            let span = virtual_end.checked_sub(entry.virtual_offset)
                .filter(|value| *value != 0)
                .ok_or(BktrError::InvalidPatchPhysicalRange)?;
            let physical_end = entry.physical_offset.checked_add(span)
                .ok_or(BktrError::InvalidPatchPhysicalRange)?;
            if physical_end > info.patch_physical_size() {
                return Err(BktrError::InvalidPatchPhysicalRange);
            }
        }

        if subsection_entries.iter().any(|entry| entry.physical_offset >= info.patch_physical_size()) {
            return Err(BktrError::InvalidPatchPhysicalRange);
        }

        Ok(Self {
            virtual_romfs_size,
            patch_physical_size: info.patch_physical_size(),
            subsection_table_total_size,
            relocation_buckets,
            relocation_entries,
            subsection_buckets,
            subsection_entries,
            _memory_reservation: reservation,
        })
    }

    pub fn virtual_romfs_size(&self) -> u64 { self.virtual_romfs_size }
    pub fn patch_physical_size(&self) -> u64 { self.patch_physical_size }
    pub fn subsection_table_total_size(&self) -> u64 { self.subsection_table_total_size }
    pub fn relocation_buckets(&self) -> &[BktrRelocationBucket] { &self.relocation_buckets }
    pub fn relocation_entries(&self) -> &[BktrRelocationEntry] { &self.relocation_entries }
    pub fn subsection_buckets(&self) -> &[BktrSubsectionBucket] { &self.subsection_buckets }
    pub fn subsection_entries(&self) -> &[BktrSubsectionEntry] { &self.subsection_entries }

    fn relocation_index(&self, offset: u64) -> Result<usize, BktrError> {
        if offset >= self.virtual_romfs_size {
            return Err(BktrError::InvalidVirtualRange);
        }
        find_predecessor(&self.relocation_entries, offset, |entry| entry.virtual_offset)
            .ok_or(BktrError::InvalidVirtualRange)
    }

    fn subsection_index(&self, offset: u64) -> Result<usize, BktrError> {
        if offset >= self.patch_physical_size {
            return Err(BktrError::InvalidPatchPhysicalRange);
        }
        find_predecessor(&self.subsection_entries, offset, |entry| entry.physical_offset)
            .ok_or(BktrError::InvalidPatchPhysicalRange)
    }
}

fn find_predecessor<T, F>(items: &[T], value: u64, key: F) -> Option<usize>
where
    F: Fn(&T) -> u64,
{
    let mut low = 0usize;
    let mut high = items.len();
    while low < high {
        let middle = low + (high - low) / 2;
        if key(&items[middle]) <= value {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low.checked_sub(1)
}

fn checked_bucket_layout(bytes: &[u8], entry_size: usize) -> Result<usize, BktrError> {
    if bytes.len() < BKTR_BLOCK_HEADER_SIZE || bytes.len() % BKTR_BUCKET_SIZE != 0 {
        return Err(BktrError::InvalidBucketTableSize);
    }
    let count = usize::try_from(read_u32(bytes, 4)).map_err(|_| BktrError::InvalidBucketCount)?;
    if count == 0 || count > BKTR_MAXIMUM_BUCKETS {
        return Err(BktrError::InvalidBucketCount);
    }
    let expected = BKTR_BLOCK_HEADER_SIZE.checked_add(
        count.checked_mul(BKTR_BUCKET_SIZE).ok_or(BktrError::InvalidBucketTableSize)?,
    ).ok_or(BktrError::InvalidBucketTableSize)?;
    if expected != bytes.len() || entry_size == 0 {
        return Err(BktrError::InvalidBucketTableSize);
    }
    Ok(count)
}

fn parse_relocation_tree(
    bytes: &[u8],
    expected_entries: u32,
) -> Result<(u64, Vec<BktrRelocationBucket>, Vec<BktrRelocationEntry>), BktrError> {
    let count = checked_bucket_layout(bytes, BKTR_RELOCATION_ENTRY_SIZE)?;
    let virtual_size = read_u64(bytes, 8);
    if virtual_size == 0 {
        return Err(BktrError::InvalidBucketBoundary);
    }
    let expected_entries = usize::try_from(expected_entries).map_err(|_| BktrError::InvalidEntryCount)?;
    if expected_entries == 0 || expected_entries > BKTR_MAXIMUM_TOTAL_ENTRIES {
        return Err(BktrError::InvalidEntryCount);
    }

    let mut offsets = Vec::new();
    offsets.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailure)?;
    for index in 0..count {
        let value = read_u64(bytes, 0x10 + index * 8);
        if (index == 0 && value != 0)
            || (index > 0 && value <= offsets[index - 1])
            || value >= virtual_size
        {
            return Err(BktrError::InvalidBucketBoundary);
        }
        offsets.push(value);
    }

    let mut buckets = Vec::new();
    let mut entries = Vec::new();
    buckets.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailure)?;
    entries.try_reserve_exact(expected_entries).map_err(|_| BktrError::AllocationFailure)?;
    let mut total = 0usize;

    for index in 0..count {
        let start = offsets[index];
        let end = offsets.get(index + 1).copied().unwrap_or(virtual_size);
        let base = BKTR_BLOCK_HEADER_SIZE + index * BKTR_BUCKET_SIZE;
        let entry_count = usize::try_from(read_u32(bytes, base + 4))
            .map_err(|_| BktrError::InvalidBucketEntryCount)?;
        if entry_count == 0 || entry_count > BKTR_MAXIMUM_RELOCATION_ENTRIES_PER_BUCKET
            || read_u64(bytes, base + 8) != end
        {
            return Err(BktrError::InvalidBucketEntryCount);
        }
        let first = entries.len();
        let mut previous = None;
        for entry_index in 0..entry_count {
            let offset = base + 0x10 + entry_index * BKTR_RELOCATION_ENTRY_SIZE;
            let virtual_offset = read_u64(bytes, offset);
            let physical_offset = read_u64(bytes, offset + 8);
            let flags = read_u32(bytes, offset + 0x10);
            if flags > 1 {
                return Err(BktrError::InvalidPatchSourceFlag);
            }
            if virtual_offset < start || virtual_offset >= end
                || previous.is_some_and(|value| virtual_offset <= value)
            {
                return Err(BktrError::EntriesNotSorted);
            }
            if entry_index == 0 && virtual_offset != start {
                return Err(BktrError::FirstEntryNotAtBucketStart);
            }
            if entries.len() >= expected_entries {
                return Err(BktrError::InvalidEntryCount);
            }
            entries.push(BktrRelocationEntry {
                virtual_offset,
                physical_offset,
                is_patch: flags == 1,
            });
            previous = Some(virtual_offset);
        }
        total = total.checked_add(entry_count).ok_or(BktrError::InvalidEntryCount)?;
        buckets.push(BktrRelocationBucket {
            start,
            end,
            first_entry: first,
            entry_count,
        });
    }

    if total != expected_entries {
        return Err(BktrError::InvalidEntryCount);
    }
    Ok((virtual_size, buckets, entries))
}

fn parse_subsection_tree(
    bytes: &[u8],
    expected_entries: u32,
) -> Result<(u64, Vec<BktrSubsectionBucket>, Vec<BktrSubsectionEntry>), BktrError> {
    let count = checked_bucket_layout(bytes, BKTR_SUBSECTION_ENTRY_SIZE)?;
    let total_size = read_u64(bytes, 8);
    if total_size == 0 {
        return Err(BktrError::InvalidBucketBoundary);
    }
    let expected_entries = usize::try_from(expected_entries).map_err(|_| BktrError::InvalidEntryCount)?;
    if expected_entries == 0 || expected_entries > BKTR_MAXIMUM_TOTAL_ENTRIES {
        return Err(BktrError::InvalidEntryCount);
    }

    let mut offsets = Vec::new();
    offsets.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailure)?;
    for index in 0..count {
        let value = read_u64(bytes, 0x10 + index * 8);
        if (index == 0 && value != 0)
            || (index > 0 && value <= offsets[index - 1])
            || value >= total_size
        {
            return Err(BktrError::InvalidBucketBoundary);
        }
        offsets.push(value);
    }

    let mut buckets = Vec::new();
    let mut entries = Vec::new();
    buckets.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailure)?;
    entries.try_reserve_exact(expected_entries).map_err(|_| BktrError::AllocationFailure)?;
    let mut total = 0usize;

    for index in 0..count {
        let start = offsets[index];
        let end = offsets.get(index + 1).copied().unwrap_or(total_size);
        let base = BKTR_BLOCK_HEADER_SIZE + index * BKTR_BUCKET_SIZE;
        let entry_count = usize::try_from(read_u32(bytes, base + 4))
            .map_err(|_| BktrError::InvalidBucketEntryCount)?;
        if entry_count == 0 || entry_count > BKTR_MAXIMUM_SUBSECTION_ENTRIES_PER_BUCKET
            || read_u64(bytes, base + 8) != end
        {
            return Err(BktrError::InvalidBucketEntryCount);
        }
        let first = entries.len();
        let mut previous = None;
        for entry_index in 0..entry_count {
            let offset = base + 0x10 + entry_index * BKTR_SUBSECTION_ENTRY_SIZE;
            let physical_offset = read_u64(bytes, offset);
            if physical_offset < start || physical_offset >= end
                || previous.is_some_and(|value| physical_offset <= value)
            {
                return Err(BktrError::EntriesNotSorted);
            }
            if entry_index == 0 && physical_offset != start {
                return Err(BktrError::FirstEntryNotAtBucketStart);
            }
            if entries.len() >= expected_entries {
                return Err(BktrError::InvalidEntryCount);
            }
            entries.push(BktrSubsectionEntry {
                physical_offset,
                ctr_value: read_u32(bytes, offset + 0x0c),
            });
            previous = Some(physical_offset);
        }
        total = total.checked_add(entry_count).ok_or(BktrError::InvalidEntryCount)?;
        buckets.push(BktrSubsectionBucket {
            start,
            end,
            first_entry: first,
            entry_count,
        });
    }

    if total != expected_entries {
        return Err(BktrError::InvalidEntryCount);
    }
    Ok((total_size, buckets, entries))
}

/// Patch NCA physical reader which applies AES-CTR-Ex for the specified
/// subsection. A call never crosses a subsection boundary.
pub trait BktrPatchSource {
    fn len(&self) -> u64;
    fn is_stable(&self) -> bool;
    fn read_at_with_subsection_ctr(
        &self,
        offset: u64,
        ctr_value: u32,
        output: &mut [u8],
    ) -> Result<(), SourceReadError>;
    fn is_empty(&self) -> bool { self.len() == 0 }
}

/// Virtual RomFS source composed from a verified base RomFS and patch-physical
/// reader. IVFC authentication of the composed source is a separate mandatory
/// gate and is intentionally not done in this adapter.
pub struct BktrVirtualRomFsSource<'a> {
    trees: &'a BktrTreePair,
    base_romfs: &'a dyn ReadAt,
    patch_physical: &'a dyn BktrPatchSource,
    base_len: u64,
    patch_len: u64,
}

impl<'a> BktrVirtualRomFsSource<'a> {
    pub fn new(
        trees: &'a BktrTreePair,
        base_romfs: &'a dyn ReadAt,
        patch_physical: &'a dyn BktrPatchSource,
    ) -> Result<Self, BktrError> {
        if !base_romfs.is_stable() || !patch_physical.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        if patch_physical.len() < trees.patch_physical_size {
            return Err(BktrError::InvalidPatchPhysicalRange);
        }
        Ok(Self {
            trees,
            base_romfs,
            patch_physical,
            base_len: base_romfs.len(),
            patch_len: patch_physical.len(),
        })
    }

    fn sources_are_stable(&self) -> bool {
        self.base_romfs.is_stable()
            && self.base_romfs.len() == self.base_len
            && self.patch_physical.is_stable()
            && self.patch_physical.len() == self.patch_len
    }

    fn read_virtual_range(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.trees.virtual_romfs_size
            || requested > self.trees.virtual_romfs_size - offset
        {
            return Err(SourceReadError::OutOfBounds);
        }
        if !self.sources_are_stable() {
            return Err(SourceReadError::SourceChanged);
        }

        let mut virtual_cursor = offset;
        let mut output_cursor = 0usize;
        while output_cursor < output.len() {
            let relocation_index = self.trees.relocation_index(virtual_cursor)
                .map_err(|_| SourceReadError::OutOfBounds)?;
            let relocation = self.trees.relocation_entries[relocation_index];
            let relocation_end = self.trees.relocation_entries.get(relocation_index + 1)
                .map_or(self.trees.virtual_romfs_size, |entry| entry.virtual_offset);
            let relocation_remaining = relocation_end.checked_sub(virtual_cursor)
                .filter(|value| *value != 0)
                .ok_or(SourceReadError::OutOfBounds)?;
            let source_offset = relocation.physical_offset
                .checked_add(virtual_cursor - relocation.virtual_offset)
                .ok_or(SourceReadError::OutOfBounds)?;
            let requested_remaining = u64::try_from(output.len() - output_cursor)
                .map_err(|_| SourceReadError::OutOfBounds)?;
            let mut amount = usize::try_from(relocation_remaining.min(requested_remaining))
                .map_err(|_| SourceReadError::OutOfBounds)?;

            if relocation.is_patch {
                let subsection_index = self.trees.subsection_index(source_offset)
                    .map_err(|_| SourceReadError::OutOfBounds)?;
                let subsection = self.trees.subsection_entries[subsection_index];
                let subsection_end = self.trees.subsection_entries.get(subsection_index + 1)
                    .map_or(self.trees.patch_physical_size, |entry| entry.physical_offset);
                let subsection_remaining = subsection_end.checked_sub(source_offset)
                    .filter(|value| *value != 0)
                    .ok_or(SourceReadError::OutOfBounds)?;
                amount = amount.min(
                    usize::try_from(subsection_remaining).map_err(|_| SourceReadError::OutOfBounds)?,
                );
                self.patch_physical.read_at_with_subsection_ctr(
                    source_offset,
                    subsection.ctr_value,
                    &mut output[output_cursor..output_cursor + amount],
                )?;
            } else {
                let source_end = source_offset.checked_add(
                    u64::try_from(amount).map_err(|_| SourceReadError::OutOfBounds)?,
                ).ok_or(SourceReadError::OutOfBounds)?;
                if source_end > self.base_len {
                    return Err(SourceReadError::OutOfBounds);
                }
                self.base_romfs.read_exact_at(
                    source_offset,
                    &mut output[output_cursor..output_cursor + amount],
                    self.base_len,
                )?;
            }

            if amount == 0 {
                return Err(SourceReadError::OutOfBounds);
            }
            output_cursor = output_cursor.checked_add(amount)
                .ok_or(SourceReadError::OutOfBounds)?;
            virtual_cursor = virtual_cursor.checked_add(
                u64::try_from(amount).map_err(|_| SourceReadError::OutOfBounds)?,
            ).ok_or(SourceReadError::OutOfBounds)?;
        }

        if !self.sources_are_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

impl ReadAt for BktrVirtualRomFsSource<'_> {
    fn len(&self) -> u64 {
        if self.sources_are_stable() { self.trees.virtual_romfs_size } else { 0 }
    }
    fn is_stable(&self) -> bool { self.sources_are_stable() }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let result = self.read_virtual_range(offset, output);
        if result.is_err() {
            // Do not leave a partially composed plaintext range in a caller's
            // buffer when a later relocation/subsection read fails.
            output.fill(0);
        }
        result
    }
}

pub fn abi_self_check() -> bool {
    BKTR_FS_HEADER_SIZE == 0x200
        && BKTR_PATCH_INFO_OFFSET == 0x100
        && BKTR_IVFC_HEADER_SIZE == 0xE0
        && BKTR_TREE_HEADER_SIZE == 0x20
        && BKTR_BLOCK_HEADER_SIZE == 0x4000
        && BKTR_MAXIMUM_BUCKETS == 2046
        && BKTR_MAXIMUM_RELOCATION_ENTRIES_PER_BUCKET == 818
        && BKTR_MAXIMUM_SUBSECTION_ENTRIES_PER_BUCKET == 1023
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn tree_header(
        bytes: &mut [u8],
        offset: usize,
        tree_offset: u64,
        tree_size: u64,
        entry_count: u32,
    ) {
        put_u64(bytes, offset, tree_offset);
        put_u64(bytes, offset + 8, tree_size);
        bytes[offset + 0x10..offset + 0x14].copy_from_slice(b"BKTR");
        put_u32(bytes, offset + 0x14, 1);
        put_u32(bytes, offset + 0x18, entry_count);
    }
    fn make_patch_info(
        section_size: u64,
        tree_size: u64,
        relocation_entry_count: u32,
        subsection_entry_count: u32,
    ) -> Vec<u8> {
        let relocation_offset = section_size - tree_size * 2;
        let subsection_offset = relocation_offset + tree_size;
        let mut header = vec![0u8; BKTR_FS_HEADER_SIZE];
        header[BKTR_IVFC_HEADER_OFFSET..BKTR_IVFC_HEADER_OFFSET + 4].copy_from_slice(b"IVFC");
        put_u32(&mut header, BKTR_IVFC_HEADER_OFFSET + 8, 32);
        put_u32(&mut header, BKTR_IVFC_HEADER_OFFSET + 0x0c, 1);
        put_u64(&mut header, BKTR_IVFC_HEADER_OFFSET + 0x10, 0);
        put_u64(&mut header, BKTR_IVFC_HEADER_OFFSET + 0x18, 8);
        put_u32(&mut header, BKTR_IVFC_HEADER_OFFSET + 0x20, 8);
        tree_header(
            &mut header,
            BKTR_PATCH_INFO_OFFSET,
            relocation_offset,
            tree_size,
            relocation_entry_count,
        );
        tree_header(
            &mut header,
            BKTR_PATCH_INFO_OFFSET + BKTR_TREE_HEADER_SIZE,
            subsection_offset,
            tree_size,
            subsection_entry_count,
        );
        header
    }
    fn make_relocation_tree(total: u64, entries: &[(u64, u64, u32)]) -> Vec<u8> {
        let mut bytes = vec![0u8; BKTR_BLOCK_HEADER_SIZE + BKTR_BUCKET_SIZE];
        put_u32(&mut bytes, 4, 1);
        put_u64(&mut bytes, 8, total);
        put_u64(&mut bytes, 0x10, 0);
        let bucket = BKTR_BLOCK_HEADER_SIZE;
        put_u32(&mut bytes, bucket + 4, entries.len() as u32);
        put_u64(&mut bytes, bucket + 8, total);
        for (index, (virtual_offset, physical_offset, flags)) in entries.iter().enumerate() {
            let offset = bucket + 0x10 + index * BKTR_RELOCATION_ENTRY_SIZE;
            put_u64(&mut bytes, offset, *virtual_offset);
            put_u64(&mut bytes, offset + 8, *physical_offset);
            put_u32(&mut bytes, offset + 0x10, *flags);
        }
        bytes
    }
    fn make_subsection_tree(total: u64, entries: &[(u64, u32)]) -> Vec<u8> {
        let mut bytes = vec![0u8; BKTR_BLOCK_HEADER_SIZE + BKTR_BUCKET_SIZE];
        put_u32(&mut bytes, 4, 1);
        put_u64(&mut bytes, 8, total);
        put_u64(&mut bytes, 0x10, 0);
        let bucket = BKTR_BLOCK_HEADER_SIZE;
        put_u32(&mut bytes, bucket + 4, entries.len() as u32);
        put_u64(&mut bytes, bucket + 8, total);
        for (index, (physical_offset, ctr)) in entries.iter().enumerate() {
            let offset = bucket + 0x10 + index * BKTR_SUBSECTION_ENTRY_SIZE;
            put_u64(&mut bytes, offset, *physical_offset);
            put_u32(&mut bytes, offset + 0x0c, *ctr);
        }
        bytes
    }
    struct PlainPatchSource<'a>(&'a dyn ReadAt);
    impl BktrPatchSource for PlainPatchSource<'_> {
        fn len(&self) -> u64 { self.0.len() }
        fn is_stable(&self) -> bool { self.0.is_stable() }
        fn read_at_with_subsection_ctr(
            &self, offset: u64, _ctr: u32, output: &mut [u8],
        ) -> Result<(), SourceReadError> {
            self.0.read_exact_at(offset, output, self.0.len())
        }
    }

    #[test]
    fn parses_bktr_patch_info_and_single_bucket_trees() {
        let tree_size = (BKTR_BLOCK_HEADER_SIZE + BKTR_BUCKET_SIZE) as u64;
        let section_size = tree_size * 2 + 0x8000;
        let info_bytes = make_patch_info(section_size, tree_size, 1, 1);
        let info = BktrPatchInfo::parse(&info_bytes, section_size).unwrap();
        let relocation = make_relocation_tree(8, &[(0, 0, 1)]);
        let subsection = make_subsection_tree(info.subsection_tree.offset, &[(0, 0x1234)]);
        let trees = BktrTreePair::parse(&info, &relocation, &subsection).unwrap();
        assert_eq!(trees.virtual_romfs_size(), 8);
        assert_eq!(trees.subsection_entries()[0].ctr_value, 0x1234);
        assert_eq!(info.ivfc_levels[0].block_size(), Some(256));
    }

    #[test]
    fn composes_reads_across_base_patch_and_subsection_boundaries() {
        let tree_size = (BKTR_BLOCK_HEADER_SIZE + BKTR_BUCKET_SIZE) as u64;
        let section_size = tree_size * 2 + 0x8000;
        let info = BktrPatchInfo::parse(&make_patch_info(section_size, tree_size, 2, 2), section_size).unwrap();
        let relocation = make_relocation_tree(8, &[(0, 0, 0), (4, 1, 1)]);
        let subsection = make_subsection_tree(info.subsection_tree.offset, &[(0, 7), (3, 9)]);
        let trees = BktrTreePair::parse(&info, &relocation, &subsection).unwrap();

        let base = SliceSource::new(b"BASE");
        let mut patch_bytes = vec![0u8; trees.patch_physical_size() as usize];
        patch_bytes[..5].copy_from_slice(b"PATCH");
        let patch = SliceSource::new(&patch_bytes);
        let patch_source = PlainPatchSource(&patch);
        let composed = BktrVirtualRomFsSource::new(&trees, &base, &patch_source).unwrap();
        let mut output = [0u8; 8];
        composed.read_at(0, &mut output).unwrap();
        assert_eq!(&output, b"BASEATCH");
    }

    #[test]
    fn rejects_invalid_bktr_magic_and_unsorted_entries() {
        let tree_size = (BKTR_BLOCK_HEADER_SIZE + BKTR_BUCKET_SIZE) as u64;
        let section_size = tree_size * 2 + 0x8000;
        let mut info = make_patch_info(section_size, tree_size, 1, 1);
        info[BKTR_PATCH_INFO_OFFSET + 0x10] = 0;
        assert_eq!(BktrPatchInfo::parse(&info, section_size).err(), Some(BktrError::InvalidBktrMagic));

        let info = BktrPatchInfo::parse(&make_patch_info(section_size, tree_size, 1, 1), section_size).unwrap();
        let relocation = make_relocation_tree(8, &[(1, 0, 0)]);
        let subsection = make_subsection_tree(info.subsection_tree.offset, &[(0, 1)]);
        assert_eq!(
            BktrTreePair::parse(&info, &relocation, &subsection).err(),
            Some(BktrError::FirstEntryNotAtBucketStart),
        );
    }
}
