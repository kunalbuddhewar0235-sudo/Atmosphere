//! Bounded BKTR patch metadata and indirect-storage reader.
//!
//! This is a read-only port of Atmosphere's IndirectStorage mapping contract.
//! Callers must authenticate the enclosing NCA header and section before
//! constructing this reader. AES-CTR-EX is parsed but intentionally not
//! applied by this module; encrypted patch sections must pass through that
//! transform before their bytes are exposed to RomFS.

use std::sync::Arc;
use crate::package::{ReadAt, SourceReadError};
use crate::memory_pools::{reserve_active_memory_pool, MemoryPoolKind, MemoryPoolLease};

pub const BKTR_MAGIC: u32 = u32::from_le_bytes(*b"BKTR");
pub const BKTR_VERSION: u32 = 1;
pub const BKTR_BUCKET_HEADER_SIZE: usize = 0x10;
pub const BKTR_NODE_SIZE: usize = 16 * 1024;
pub const BKTR_NODE_HEADER_SIZE: usize = 0x10;
pub const BKTR_INDIRECT_ENTRY_SIZE: usize = 0x14;
pub const BKTR_AES_CTR_EX_ENTRY_SIZE: usize = 0x10;
pub const BKTR_MAX_READ_BYTES: usize = 1024 * 1024;
pub const BKTR_MAX_TABLE_BYTES: usize = 34 * 1024 * 1024;
const NODE_OFFSET_CAPACITY: usize = (BKTR_NODE_SIZE - BKTR_NODE_HEADER_SIZE) / 8;
const INDIRECT_ENTRIES_PER_SET: usize =
    (BKTR_NODE_SIZE - BKTR_NODE_HEADER_SIZE) / BKTR_INDIRECT_ENTRY_SIZE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BktrError {
    HeaderTooSmall,
    InvalidBucketHeader,
    InvalidBucketRange,
    TableTooLarge,
    UnsupportedIndexDepth,
    TruncatedTable,
    InvalidNode,
    InvalidEntrySet,
    InvalidEntry,
    InvalidStorageIndex,
    InvalidReadRange,
    SourceChanged,
    SourceRead,
    AllocationFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrBucketHeader {
    pub magic: u32,
    pub version: u32,
    pub entry_count: u32,
    pub reserved: u32,
}

impl BktrBucketHeader {
    fn parse(bytes: &[u8]) -> Result<Self, BktrError> {
        if bytes.len() < BKTR_BUCKET_HEADER_SIZE {
            return Err(BktrError::HeaderTooSmall);
        }
        let value = Self {
            magic: read_u32(bytes, 0),
            version: read_u32(bytes, 4),
            entry_count: read_u32(bytes, 8),
            reserved: read_u32(bytes, 12),
        };
        if value.magic != BKTR_MAGIC || value.version > BKTR_VERSION || value.entry_count == 0 {
            return Err(BktrError::InvalidBucketHeader);
        }
        Ok(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrBucketInfo {
    /// Offset within plaintext NCA filesystem-section storage.
    pub offset: u64,
    /// Length of the metadata table storage.
    pub size: u64,
    /// BucketTree header embedded in the NCA filesystem header.
    pub header: BktrBucketHeader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrPatchInfo {
    pub indirect: Option<BktrBucketInfo>,
    pub aes_ctr_ex: Option<BktrBucketInfo>,
}

impl BktrPatchInfo {
    /// Parse the 0x40-byte NCA PatchInfo structure at filesystem-header 0x100.
    pub fn parse_from_fs_header(
        fs_header: &[u8],
        section_size: u64,
    ) -> Result<Self, BktrError> {
        if fs_header.len() < 0x140 {
            return Err(BktrError::HeaderTooSmall);
        }
        let indirect = parse_bucket_info(&fs_header[0x100..0x120], section_size)?;
        let aes_ctr_ex = parse_bucket_info(&fs_header[0x120..0x140], section_size)?;
        Ok(Self { indirect, aes_ctr_ex })
    }

    pub fn has_indirect_table(&self) -> bool { self.indirect.is_some() }
    pub fn has_aes_ctr_ex_table(&self) -> bool { self.aes_ctr_ex.is_some() }
}

fn parse_bucket_info(bytes: &[u8], section_size: u64) -> Result<Option<BktrBucketInfo>, BktrError> {
    let offset = read_i64(bytes, 0);
    let size = read_i64(bytes, 8);
    let header_is_zero = bytes[16..32].iter().all(|byte| *byte == 0);
    if offset == 0 && size == 0 && header_is_zero {
        return Ok(None);
    }
    if offset < 0 || size <= 0 {
        return Err(BktrError::InvalidBucketRange);
    }
    let offset = offset as u64;
    let size = size as u64;
    let end = offset.checked_add(size).ok_or(BktrError::InvalidBucketRange)?;
    if end > section_size {
        return Err(BktrError::InvalidBucketRange);
    }
    let header = BktrBucketHeader::parse(&bytes[16..32])?;
    Ok(Some(BktrBucketInfo { offset, size, header }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrIndirectEntry {
    pub virtual_offset: u64,
    pub physical_offset: u64,
    /// 0 selects original/base storage; 1 selects the patch NCA data prefix.
    pub storage_index: u32,
}

#[derive(Clone, Debug)]
pub struct BktrIndirectIndex {
    entries: Vec<BktrIndirectEntry>,
    start_offset: u64,
    end_offset: u64,
    _pool_lease: Option<Arc<MemoryPoolLease>>,
}

impl BktrIndirectIndex {
    /// Parse a 16-KiB-node indirect BucketTree. The BucketTree header is
    /// embedded in BktrBucketInfo; storage at info.offset begins with L1 nodes.
    /// The common L1-indexed representation is supported; a second L2 node
    /// layer is rejected rather than interpreted as a flat array.
    pub fn read_from(source: &dyn ReadAt, info: BktrBucketInfo) -> Result<Self, BktrError> {
        Self::read_from_at(source, info.offset, info)
    }

    /// Parse the same table from a metadata view whose byte zero is not
    /// necessarily the NCA section's indirect_offset (for example, a
    /// separately decrypted and hash-verified metadata view).
    pub fn read_from_at(
        source: &dyn ReadAt,
        table_source_offset: u64,
        info: BktrBucketInfo,
    ) -> Result<Self, BktrError> {
        if !source.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        let count = info.header.entry_count as usize;
        let entry_set_count = count
            .checked_add(INDIRECT_ENTRIES_PER_SET - 1)
            .ok_or(BktrError::InvalidBucketHeader)?
            / INDIRECT_ENTRIES_PER_SET;
        if entry_set_count == 0 || entry_set_count > NODE_OFFSET_CAPACITY {
            return Err(BktrError::UnsupportedIndexDepth);
        }
        let entry_storage_size = entry_set_count
            .checked_mul(BKTR_NODE_SIZE)
            .ok_or(BktrError::InvalidBucketRange)?;
        let required_size = BKTR_NODE_SIZE
            .checked_add(entry_storage_size)
            .ok_or(BktrError::InvalidBucketRange)?;
        if required_size > info.size as usize {
            return Err(BktrError::TruncatedTable);
        }
        if required_size > BKTR_MAX_TABLE_BYTES {
            return Err(BktrError::TableTooLarge);
        }
        let persistent_bytes = count.checked_mul(core::mem::size_of::<BktrIndirectEntry>())
            .and_then(|bytes| bytes.checked_add(entry_set_count.checked_mul(core::mem::size_of::<u64>())?))
            .ok_or(BktrError::AllocationFailed)?;
        let parse_reserve = persistent_bytes.checked_add(2 * BKTR_NODE_SIZE)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .filter(|bytes| *bytes > 0)
            .ok_or(BktrError::AllocationFailed)?;
        let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, parse_reserve)
            .map_err(|_| BktrError::AllocationFailed)?;

        let mut l1 = Vec::new();
        l1.try_reserve_exact(BKTR_NODE_SIZE).map_err(|_| BktrError::AllocationFailed)?;
        l1.resize(BKTR_NODE_SIZE, 0);
        source.read_exact_at(table_source_offset, &mut l1, source.len()).map_err(map_read_error)?;

        let l1_index = read_i32(&l1, 0);
        let l1_count = read_i32(&l1, 4);
        let end_i64 = read_i64(&l1, 8);
        if l1_index != 0 || l1_count < 1 || l1_count as usize != entry_set_count || end_i64 <= 0 {
            return Err(BktrError::InvalidNode);
        }
        let end_offset = end_i64 as u64;

        let mut starts = Vec::new();
        starts.try_reserve_exact(entry_set_count).map_err(|_| BktrError::AllocationFailed)?;
        for index in 0..entry_set_count {
            let start = read_i64(&l1, BKTR_NODE_HEADER_SIZE + index * 8);
            if start < 0 || start as u64 >= end_offset
                || starts.last().is_some_and(|previous| *previous >= start as u64)
            {
                return Err(BktrError::InvalidNode);
            }
            starts.push(start as u64);
        }

        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailed)?;
        for set_index in 0..entry_set_count {
            let set_offset = table_source_offset
                .checked_add(BKTR_NODE_SIZE as u64)
                .and_then(|base| base.checked_add((set_index * BKTR_NODE_SIZE) as u64))
                .ok_or(BktrError::InvalidBucketRange)?;
            let mut set = Vec::new();
            set.try_reserve_exact(BKTR_NODE_SIZE).map_err(|_| BktrError::AllocationFailed)?;
            set.resize(BKTR_NODE_SIZE, 0);
            source.read_exact_at(set_offset, &mut set, source.len()).map_err(map_read_error)?;

            let set_index_field = read_i32(&set, 0);
            let set_count = read_i32(&set, 4);
            let set_end = read_i64(&set, 8);
            let set_start = read_i64(&set, 16); // aliases the first entry's virtual offset
            let expected_count = (count - entries.len()).min(INDIRECT_ENTRIES_PER_SET);
            let expected_end = starts.get(set_index + 1).copied().unwrap_or(end_offset);
            if set_index_field != set_index as i32
                || set_count <= 0
                || set_count as usize != expected_count
                || set_start < 0
                || set_start as u64 != starts[set_index]
                || set_end <= set_start
                || set_end as u64 != expected_end
            {
                return Err(BktrError::InvalidEntrySet);
            }

            for entry_index in 0..set_count as usize {
                // BucketTree entry bytes begin at NodeHeaderSize (0x10).
                let pos = BKTR_NODE_HEADER_SIZE + entry_index * BKTR_INDIRECT_ENTRY_SIZE;
                let virtual_offset = read_i64(&set, pos);
                let physical_offset = read_i64(&set, pos + 8);
                let storage_index = read_i32(&set, pos + 16);
                if virtual_offset < 0 || physical_offset < 0
                    || (virtual_offset as u64) < starts[set_index]
                    || (virtual_offset as u64) >= expected_end
                    || entries.last().is_some_and(|entry: &BktrIndirectEntry| {
                        entry.virtual_offset >= virtual_offset as u64
                    })
                {
                    return Err(BktrError::InvalidEntry);
                }
                if !(0..=1).contains(&storage_index) {
                    return Err(BktrError::InvalidStorageIndex);
                }
                entries.push(BktrIndirectEntry {
                    virtual_offset: virtual_offset as u64,
                    physical_offset: physical_offset as u64,
                    storage_index: storage_index as u32,
                });
            }
        }
        if entries.len() != count
            || entries.first().map(|entry| entry.virtual_offset) != Some(starts[0])
        {
            return Err(BktrError::InvalidEntry);
        }
        if !source.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        let start_offset = starts[0];
        drop(starts);
        drop(l1);
        let retained_bytes = entries.capacity()
            .checked_mul(core::mem::size_of::<BktrIndirectEntry>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(BktrError::AllocationFailed)?;
        if retained_bytes == 0 {
            pool_lease.take();
        } else if let Some(lease) = pool_lease.as_mut() {
            lease.resize(retained_bytes).map_err(|_| BktrError::AllocationFailed)?;
        }
        Ok(Self {
            entries,
            start_offset,
            end_offset,
            _pool_lease: pool_lease.map(Arc::new),
        })
    }

    pub fn start_offset(&self) -> u64 { self.start_offset }
    pub fn end_offset(&self) -> u64 { self.end_offset }
    pub fn entry_count(&self) -> usize { self.entries.len() }
    pub fn entries(&self) -> &[BktrIndirectEntry] { &self.entries }

    fn entry_index_for(&self, offset: u64) -> Result<usize, BktrError> {
        self.entries.partition_point(|entry| entry.virtual_offset <= offset)
            .checked_sub(1)
            .ok_or(BktrError::InvalidReadRange)
    }
}

/// AES-CTR-EX table entry. The binary layout matches Atmosphère:
/// offset:i64, encryption:u8, reserved:[u8;3], generation:i32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BktrAesCtrExEntry {
    pub offset: u64,
    /// 0 = encrypted, 1 = plaintext.
    pub encrypted: bool,
    pub generation: u32,
}

#[derive(Clone, Debug)]
pub struct BktrAesCtrExIndex {
    entries: Vec<BktrAesCtrExEntry>,
    end_offset: u64,
    _pool_lease: Option<Arc<MemoryPoolLease>>,
}

impl BktrAesCtrExIndex {
    /// Parse the AES-CTR-EX BucketTree table from an authenticated metadata
    /// view. Its entry size is 0x10 bytes and node size is 16 KiB.
    pub fn read_from_at(
        source: &dyn ReadAt,
        table_source_offset: u64,
        info: BktrBucketInfo,
    ) -> Result<Self, BktrError> {
        if !source.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        let entries_per_set = (BKTR_NODE_SIZE - BKTR_NODE_HEADER_SIZE)
            / BKTR_AES_CTR_EX_ENTRY_SIZE;
        let count = info.header.entry_count as usize;
        let set_count = count.checked_add(entries_per_set - 1)
            .ok_or(BktrError::InvalidBucketHeader)? / entries_per_set;
        if set_count == 0 || set_count > NODE_OFFSET_CAPACITY {
            return Err(BktrError::UnsupportedIndexDepth);
        }
        let required = BKTR_NODE_SIZE.checked_add(
            set_count.checked_mul(BKTR_NODE_SIZE).ok_or(BktrError::InvalidBucketRange)?
        ).ok_or(BktrError::InvalidBucketRange)?;
        if required > info.size as usize {
            return Err(BktrError::TruncatedTable);
        }
        if required > BKTR_MAX_TABLE_BYTES {
            return Err(BktrError::TableTooLarge);
        }
        let persistent_bytes = count.checked_mul(core::mem::size_of::<BktrAesCtrExEntry>())
            .and_then(|bytes| bytes.checked_add(set_count.checked_mul(core::mem::size_of::<u64>())?))
            .ok_or(BktrError::AllocationFailed)?;
        let parse_reserve = persistent_bytes.checked_add(2 * BKTR_NODE_SIZE)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .filter(|bytes| *bytes > 0)
            .ok_or(BktrError::AllocationFailed)?;
        let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, parse_reserve)
            .map_err(|_| BktrError::AllocationFailed)?;

        let mut l1 = vec![0u8; BKTR_NODE_SIZE];
        source.read_exact_at(table_source_offset, &mut l1, source.len()).map_err(map_read_error)?;
        let l1_index = read_i32(&l1, 0);
        let l1_count = read_i32(&l1, 4);
        let end = read_i64(&l1, 8);
        if l1_index != 0 || l1_count < 1 || l1_count as usize != set_count
            || end <= 0 || end as u64 > info.offset
        {
            return Err(BktrError::InvalidNode);
        }
        let end_offset = end as u64;

        let mut starts = Vec::new();
        starts.try_reserve_exact(set_count).map_err(|_| BktrError::AllocationFailed)?;
        for i in 0..set_count {
            let value = read_i64(&l1, BKTR_NODE_HEADER_SIZE + i * 8);
            if value < 0 || value as u64 >= end_offset || value as u64 % 16 != 0
                || starts.last().is_some_and(|prev| *prev >= value as u64)
            {
                return Err(BktrError::InvalidNode);
            }
            starts.push(value as u64);
        }

        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| BktrError::AllocationFailed)?;
        for set_index in 0..set_count {
            let set_offset = table_source_offset
                .checked_add(BKTR_NODE_SIZE as u64)
                .and_then(|v| v.checked_add((set_index * BKTR_NODE_SIZE) as u64))
                .ok_or(BktrError::InvalidBucketRange)?;
            let mut set = vec![0u8; BKTR_NODE_SIZE];
            source.read_exact_at(set_offset, &mut set, source.len()).map_err(map_read_error)?;

            let index = read_i32(&set, 0);
            let set_entries = read_i32(&set, 4);
            let set_end = read_i64(&set, 8);
            let set_start = read_i64(&set, 16);
            let expected_count = (count - entries.len()).min(entries_per_set);
            let expected_end = starts.get(set_index + 1).copied().unwrap_or(end_offset);
            if index != set_index as i32 || set_entries <= 0
                || set_entries as usize != expected_count || set_start < 0
                || set_start as u64 != starts[set_index]
                || set_end <= set_start || set_end as u64 != expected_end
            {
                return Err(BktrError::InvalidEntrySet);
            }

            for entry_index in 0..set_entries as usize {
                let pos = BKTR_NODE_HEADER_SIZE + entry_index * BKTR_AES_CTR_EX_ENTRY_SIZE;
                let offset = read_i64(&set, pos);
                let encryption = set[pos + 8];
                let reserved = &set[pos + 9..pos + 12];
                let generation = read_i32(&set, pos + 12);
                if offset < 0 || (offset as u64) < starts[set_index]
                    || (offset as u64) >= expected_end || offset % 16 != 0
                    || entries.last().is_some_and(|prev: &BktrAesCtrExEntry| prev.offset >= offset as u64)
                    || encryption > 1 || reserved.iter().any(|v| *v != 0) || generation < 0
                {
                    return Err(BktrError::InvalidEntry);
                }
                entries.push(BktrAesCtrExEntry {
                    offset: offset as u64,
                    encrypted: encryption == 0,
                    generation: generation as u32,
                });
            }
        }
        if entries.len() != count || entries.first().map(|entry| entry.offset) != Some(starts[0]) {
            return Err(BktrError::InvalidEntry);
        }
        if !source.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        drop(starts);
        drop(l1);
        let retained_bytes = entries.capacity()
            .checked_mul(core::mem::size_of::<BktrAesCtrExEntry>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(BktrError::AllocationFailed)?;
        if retained_bytes == 0 {
            pool_lease.take();
        } else if let Some(lease) = pool_lease.as_mut() {
            lease.resize(retained_bytes).map_err(|_| BktrError::AllocationFailed)?;
        }
        Ok(Self { entries, end_offset, _pool_lease: pool_lease.map(Arc::new) })
    }

    pub fn entries(&self) -> &[BktrAesCtrExEntry] { &self.entries }
    pub fn end_offset(&self) -> u64 { self.end_offset }

    fn entry_index_for(&self, offset: u64) -> Result<usize, BktrError> {
        self.entries.partition_point(|entry| entry.offset <= offset)
            .checked_sub(1).ok_or(BktrError::InvalidReadRange)
    }
}

/// Read-only AES-CTR-EX storage. Metadata must already be decrypted and
/// authenticated; the underlying data source is the raw NCA filesystem section.
pub struct BktrAesCtrExStorage {
    data: Arc<dyn ReadAt + Send + Sync>,
    data_size: u64,
    counter_base: u64,
    secure_value: u32,
    key: crate::nca_crypto::SecretKey16,
    index: BktrAesCtrExIndex,
}

impl BktrAesCtrExStorage {
    pub fn open_with_metadata(
        data: Arc<dyn ReadAt + Send + Sync>,
        metadata: Arc<dyn ReadAt + Send + Sync>,
        metadata_source_offset: u64,
        info: BktrBucketInfo,
        counter_base: u64,
        secure_value: u32,
        key: crate::nca_crypto::SecretKey16,
    ) -> Result<Self, BktrError> {
        if !data.is_stable() || !metadata.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        let data_size = info.offset;
        if data_size == 0 || data_size > data.len() || data_size % 16 != 0 {
            return Err(BktrError::InvalidBucketRange);
        }
        let index = BktrAesCtrExIndex::read_from_at(
            metadata.as_ref(), metadata_source_offset, info
        )?;
        if index.end_offset != data_size || index.entries.first().map(|e| e.offset) != Some(0) {
            return Err(BktrError::InvalidEntry);
        }
        Ok(Self { data, data_size, counter_base, secure_value, key, index })
    }

    pub fn index(&self) -> &BktrAesCtrExIndex { &self.index }

    pub fn read_plain_at(&self, offset: u64, output: &mut [u8]) -> Result<(), BktrError> {
        if output.len() > BKTR_MAX_READ_BYTES {
            return Err(BktrError::InvalidReadRange);
        }
        let size = u64::try_from(output.len()).map_err(|_| BktrError::InvalidReadRange)?;
        let end = offset.checked_add(size).ok_or(BktrError::InvalidReadRange)?;
        if end > self.data_size {
            return Err(BktrError::InvalidReadRange);
        }
        if output.is_empty() { return Ok(()); }
        if !self.data.is_stable() { return Err(BktrError::SourceChanged); }

        let mut cursor = offset;
        let mut written = 0usize;
        while cursor < end {
            let entry_index = self.index.entry_index_for(cursor)?;
            let entry = self.index.entries[entry_index];
            let next_offset = self.index.entries.get(entry_index + 1)
                .map(|next| next.offset).unwrap_or(self.data_size);
            if entry.offset > cursor || next_offset <= cursor {
                return Err(BktrError::InvalidEntry);
            }
            let count = (end - cursor).min(next_offset - cursor);
            let amount = usize::try_from(count).map_err(|_| BktrError::InvalidReadRange)?;
            let output_end = written.checked_add(amount).ok_or(BktrError::InvalidReadRange)?;
            self.data.read_exact_at(
                cursor, &mut output[written..output_end], self.data.len()
            ).map_err(map_read_error)?;
            if entry.encrypted {
                let counter_offset = self.counter_base.checked_add(cursor)
                    .ok_or(BktrError::InvalidReadRange)?;
                let upper_iv = ((self.secure_value as u64) << 32) | entry.generation as u64;
                crate::nca_crypto::decrypt_aes_ctr_at_offset(
                    &mut output[written..output_end],
                    self.key.as_bytes(),
                    upper_iv,
                    counter_offset,
                ).map_err(|_| BktrError::InvalidReadRange)?;
            }
            cursor += count;
            written = output_end;
        }
        if !self.data.is_stable() { return Err(BktrError::SourceChanged); }
        Ok(())
    }
}

impl ReadAt for BktrAesCtrExStorage {
    fn len(&self) -> u64 { self.data_size }
    fn is_stable(&self) -> bool { self.data.is_stable() }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        self.read_plain_at(offset, output).map_err(|error| match error {
            BktrError::SourceChanged => SourceReadError::SourceChanged,
            BktrError::InvalidReadRange => SourceReadError::OutOfBounds,
            _ => SourceReadError::ReadFailed,
        })
    }
}

/// Two-source read-only IndirectStorage. The caller supplies the authenticated
/// original section and the authenticated/decrypted patch section.
pub struct BktrIndirectStorage {
    original: Arc<dyn ReadAt + Send + Sync>,
    patch_section: Arc<dyn ReadAt + Send + Sync>,
    patch_data_size: u64,
    index: BktrIndirectIndex,
}

impl BktrIndirectStorage {
    pub fn open(
        original: Arc<dyn ReadAt + Send + Sync>,
        patch_section: Arc<dyn ReadAt + Send + Sync>,
        info: BktrBucketInfo,
    ) -> Result<Self, BktrError> {
        if !original.is_stable() || !patch_section.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        // Atmosphere's IndirectStorage uses [0, indirect_offset) as storage 1
        // and [indirect_offset, indirect_offset + indirect_size) as its table.
        let patch_data_size = info.offset;
        if patch_data_size == 0 || patch_data_size > patch_section.len() {
            return Err(BktrError::InvalidBucketRange);
        }
        Self::open_with_metadata(
            original,
            patch_section.clone(),
            patch_section,
            info.offset,
            info,
        )
    }

    /// Open using separately prepared patch-data and indirect-table sources.
    /// This is the extension point for AES-CTR-EX-decrypted data and
    /// patch-meta-hash-verified table storage.
    pub fn open_with_metadata(
        original: Arc<dyn ReadAt + Send + Sync>,
        patch_data_source: Arc<dyn ReadAt + Send + Sync>,
        metadata_source: Arc<dyn ReadAt + Send + Sync>,
        metadata_source_offset: u64,
        info: BktrBucketInfo,
    ) -> Result<Self, BktrError> {
        if !original.is_stable() || !patch_data_source.is_stable() || !metadata_source.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        let patch_data_size = info.offset;
        if patch_data_size == 0 || patch_data_size > patch_data_source.len() {
            return Err(BktrError::InvalidBucketRange);
        }
        let index = BktrIndirectIndex::read_from_at(
            metadata_source.as_ref(),
            metadata_source_offset,
            info,
        )?;
        Ok(Self {
            original,
            patch_section: patch_data_source,
            patch_data_size,
            index,
        })
    }

    pub fn index(&self) -> &BktrIndirectIndex { &self.index }

    pub fn read_virtual_at(&self, offset: u64, output: &mut [u8]) -> Result<(), BktrError> {
        if output.len() > BKTR_MAX_READ_BYTES {
            return Err(BktrError::InvalidReadRange);
        }
        if output.is_empty() { return Ok(()); }
        let requested = u64::try_from(output.len()).map_err(|_| BktrError::InvalidReadRange)?;
        let end = offset.checked_add(requested).ok_or(BktrError::InvalidReadRange)?;
        if offset < self.index.start_offset || end > self.index.end_offset {
            return Err(BktrError::InvalidReadRange);
        }
        if !self.original.is_stable() || !self.patch_section.is_stable() {
            return Err(BktrError::SourceChanged);
        }

        let mut cursor = offset;
        let mut written = 0usize;
        while cursor < end {
            let entry_index = self.index.entry_index_for(cursor)?;
            let entry = self.index.entries[entry_index];
            let next_virtual = self.index.entries.get(entry_index + 1)
                .map(|next| next.virtual_offset)
                .unwrap_or(self.index.end_offset);
            if next_virtual <= cursor { return Err(BktrError::InvalidEntry); }
            let chunk = (end - cursor).min(next_virtual - cursor);
            let physical = entry.physical_offset
                .checked_add(cursor - entry.virtual_offset)
                .ok_or(BktrError::InvalidEntry)?;
            let physical_end = physical.checked_add(chunk).ok_or(BktrError::InvalidEntry)?;
            let (source, source_limit) = match entry.storage_index {
                0 => (self.original.as_ref(), self.original.len()),
                1 => (self.patch_section.as_ref(), self.patch_data_size),
                _ => return Err(BktrError::InvalidStorageIndex),
            };
            if physical_end > source_limit { return Err(BktrError::InvalidEntry); }
            let amount = usize::try_from(chunk).map_err(|_| BktrError::InvalidReadRange)?;
            let output_end = written.checked_add(amount).ok_or(BktrError::InvalidReadRange)?;
            source.read_exact_at(physical, &mut output[written..output_end], source.len())
                .map_err(map_read_error)?;
            cursor += chunk;
            written = output_end;
        }
        if !self.original.is_stable() || !self.patch_section.is_stable() {
            return Err(BktrError::SourceChanged);
        }
        Ok(())
    }
}

impl ReadAt for BktrIndirectStorage {
    fn len(&self) -> u64 { self.index.end_offset }
    fn is_stable(&self) -> bool {
        self.original.is_stable() && self.patch_section.is_stable()
    }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        self.read_virtual_at(offset, output).map_err(|error| match error {
            BktrError::SourceChanged => SourceReadError::SourceChanged,
            BktrError::InvalidReadRange => SourceReadError::OutOfBounds,
            _ => SourceReadError::ReadFailed,
        })
    }
}

fn map_read_error(error: SourceReadError) -> BktrError {
    match error {
        SourceReadError::SourceChanged => BktrError::SourceChanged,
        SourceReadError::OutOfBounds | SourceReadError::ReadFailed => BktrError::SourceRead,
    }
}
fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn read_i32(bytes: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn read_i64(bytes: &[u8], offset: usize) -> i64 {
    i64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

pub fn abi_self_check() -> bool {
    BKTR_MAGIC == 0x5254_4b42
        && BKTR_NODE_SIZE == 16 * 1024
        && BKTR_INDIRECT_ENTRY_SIZE == 0x14
        && BKTR_AES_CTR_EX_ENTRY_SIZE == 0x10
        && core::mem::size_of::<BktrAesCtrExEntry>() == 16
        && BKTR_MAX_READ_BYTES == 1024 * 1024
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemorySource(Vec<u8>);
    impl ReadAt for MemorySource {
        fn len(&self) -> u64 { self.0.len() as u64 }
        fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
            let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
            let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
            let source = self.0.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
            output.copy_from_slice(source);
            Ok(())
        }
    }

    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put_i64(bytes: &mut [u8], offset: usize, value: i64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn make_patch_info(table_offset: u64, table_size: u64) -> [u8; 0x200] {
        let mut header = [0u8; 0x200];
        put_i64(&mut header, 0x100, table_offset as i64);
        put_i64(&mut header, 0x108, table_size as i64);
        header[0x110..0x114].copy_from_slice(&BKTR_MAGIC.to_le_bytes());
        header[0x114..0x118].copy_from_slice(&BKTR_VERSION.to_le_bytes());
        header[0x118..0x11c].copy_from_slice(&2u32.to_le_bytes());
        header
    }

    fn make_indirect_fixture() -> (Vec<u8>, Vec<u8>, [u8; 0x200], BktrBucketInfo) {
        let table_size = BKTR_NODE_SIZE * 2;
        let patch_data = b"xxxxxxPATCH-DATA";
        let table_offset = 64usize;
        let mut patch_section = vec![0u8; table_offset + table_size];
        patch_section[..patch_data.len()].copy_from_slice(patch_data);

        // L1 node: one entry-set offset and a virtual end offset of 10.
        put_i32(&mut patch_section, table_offset, 0);
        put_i32(&mut patch_section, table_offset + 4, 1);
        put_i64(&mut patch_section, table_offset + 8, 10);
        put_i64(&mut patch_section, table_offset + 16, 0);

        // Entry set: [0,5) comes from base; [5,10) comes from patch data.
        let set = table_offset + BKTR_NODE_SIZE;
        put_i32(&mut patch_section, set, 0);
        put_i32(&mut patch_section, set + 4, 2);
        put_i64(&mut patch_section, set + 8, 10);
        put_i64(&mut patch_section, set + 16, 0);
        put_i64(&mut patch_section, set + 24, 0);
        put_i32(&mut patch_section, set + 32, 0);
        put_i64(&mut patch_section, set + 36, 5);
        put_i64(&mut patch_section, set + 44, 6);
        put_i32(&mut patch_section, set + 52, 1);

        let info = BktrBucketInfo {
            offset: table_offset as u64,
            size: table_size as u64,
            header: BktrBucketHeader { magic: BKTR_MAGIC, version: 1, entry_count: 2, reserved: 0 },
        };
        let fs_header = make_patch_info(table_offset as u64, table_size as u64);
        (b"BASE-IMAGE".to_vec(), patch_section, fs_header, info)
    }

    #[test]
    fn parses_nca_patch_info_and_rejects_out_of_range_tables() {
        let (_, patch, header, _) = make_indirect_fixture();
        let parsed = BktrPatchInfo::parse_from_fs_header(&header, patch.len() as u64).unwrap();
        assert!(parsed.indirect.is_some());
        assert!(parsed.aes_ctr_ex.is_none());

        let mut malformed = header;
        put_i64(&mut malformed, 0x108, i64::MAX);
        assert_eq!(
            BktrPatchInfo::parse_from_fs_header(&malformed, patch.len() as u64),
            Err(BktrError::InvalidBucketRange)
        );
    }

    #[test]
    fn indirect_storage_reads_original_and_patch_segments() {
        let (base, patch, _, info) = make_indirect_fixture();
        let storage = BktrIndirectStorage::open(
            Arc::new(MemorySource(base)),
            Arc::new(MemorySource(patch)),
            info,
        ).unwrap();
        assert_eq!(storage.index().entry_count(), 2);
        let mut result = [0u8; 10];
        storage.read_virtual_at(0, &mut result).unwrap();
        assert_eq!(&result[..5], b"BASE-");
        assert_eq!(&result[5..], b"PATCH");
    }

    #[test]
    fn rejects_corrupt_bucket_tree_offsets_and_storage_indices() {
        let (base, mut patch, _, info) = make_indirect_fixture();
        let set = 64 + BKTR_NODE_SIZE;
        put_i64(&mut patch, set + 36, 0);
        let result = BktrIndirectStorage::open(
            Arc::new(MemorySource(base.clone())),
            Arc::new(MemorySource(patch)),
            info,
        );
        assert_eq!(result.err(), Some(BktrError::InvalidEntry));

        let (base, mut patch, _, info) = make_indirect_fixture();
        put_i32(&mut patch, set + 32, 2);
        let result = BktrIndirectStorage::open(
            Arc::new(MemorySource(base)),
            Arc::new(MemorySource(patch)),
            info,
        );
        assert_eq!(result.err(), Some(BktrError::InvalidStorageIndex));
    }

    #[test]
    fn rejects_reads_outside_virtual_and_physical_storage() {
        let (base, patch, _, info) = make_indirect_fixture();
        let storage = BktrIndirectStorage::open(
            Arc::new(MemorySource(base)),
            Arc::new(MemorySource(patch)),
            info,
        ).unwrap();
        let mut too_long = [0u8; BKTR_MAX_READ_BYTES + 1];
        assert_eq!(storage.read_virtual_at(0, &mut too_long), Err(BktrError::InvalidReadRange));
        let mut outside = [0u8; 1];
        assert_eq!(storage.read_virtual_at(10, &mut outside), Err(BktrError::InvalidReadRange));
    }
}


impl crate::romfs::RomFsSource for BktrIndirectStorage {
    fn total_len(&self) -> u64 {
        self.index.end_offset
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), crate::romfs::RomFsError> {
        self.read_virtual_at(offset, output).map_err(|error| match error {
            BktrError::InvalidReadRange => crate::romfs::RomFsError::OutOfBounds,
            BktrError::SourceChanged => crate::romfs::RomFsError::SourceIo,
            _ => crate::romfs::RomFsError::SourceIo,
        })
    }
}


#[cfg(test)]
mod aes_ctr_ex_tests {
    use super::*;

    struct Bytes(Vec<u8>);
    impl ReadAt for Bytes {
        fn len(&self) -> u64 { self.0.len() as u64 }
        fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
            let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
            let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
            let source = self.0.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
            output.copy_from_slice(source);
            Ok(())
        }
    }

    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_i64(bytes: &mut [u8], offset: usize, value: i64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn aes_ctr_ex_reader_decrypts_only_segments_marked_encrypted() {
        use crate::nca_crypto::{decrypt_aes_ctr_at_offset, SecretKey16};

        const data_size: usize = 32;
        let secure_value = 0x1234_5678u32;
        let generation = 5u32;
        let counter_base = 0x2000u64;
        let key_bytes = [0x37u8; 16];
        let upper_iv = ((secure_value as u64) << 32) | generation as u64;

        let mut plain = [0u8; 32];
        plain[..16].copy_from_slice(b"PLAIN-TEXT-00000");
        plain[16..].copy_from_slice(b"ENCRYPTED-SEG-01");
        let mut encrypted = plain;
        decrypt_aes_ctr_at_offset(
            &mut encrypted[16..],
            &key_bytes,
            upper_iv,
            counter_base + 16,
        ).unwrap();

        // One 16-KiB entry-set stores two AES-CTR-EX records:
        // [0,16) is plaintext; [16,32) is encrypted with generation 5.
        let mut metadata = vec![0u8; BKTR_NODE_SIZE * 2];
        put_i32(&mut metadata, 0, 0);
        put_i32(&mut metadata, 4, 1);
        put_i64(&mut metadata, 8, data_size as i64);
        put_i64(&mut metadata, 16, 0);

        let set = BKTR_NODE_SIZE;
        put_i32(&mut metadata, set, 0);
        put_i32(&mut metadata, set + 4, 2);
        put_i64(&mut metadata, set + 8, data_size as i64);
        put_i64(&mut metadata, set + 16, 0);

        put_i64(&mut metadata, set + 16, 0);
        metadata[set + 24] = 1; // NotEncrypted
        put_i32(&mut metadata, set + 28, 0);

        put_i64(&mut metadata, set + 32, 16);
        metadata[set + 40] = 0; // Encrypted
        put_i32(&mut metadata, set + 44, generation as i32);

        let info = BktrBucketInfo {
            offset: data_size as u64,
            size: metadata.len() as u64,
            header: BktrBucketHeader {
                magic: BKTR_MAGIC,
                version: BKTR_VERSION,
                entry_count: 2,
                reserved: 0,
            },
        };
        let storage = BktrAesCtrExStorage::open_with_metadata(
            Arc::new(Bytes(encrypted.to_vec())),
            Arc::new(Bytes(metadata)),
            0,
            info,
            counter_base,
            secure_value,
            SecretKey16::from_bytes(&key_bytes).unwrap(),
        ).unwrap();

        let mut actual = [0u8; data_size];
        storage.read_plain_at(0, &mut actual).unwrap();
        assert_eq!(actual, plain);
        assert_eq!(storage.index().entries().len(), 2);
    }
}
