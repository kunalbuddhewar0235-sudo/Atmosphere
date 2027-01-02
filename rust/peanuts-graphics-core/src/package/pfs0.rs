//! Read-only, bounded PFS0 archive parser and entry views.

use std::collections::HashSet;

use super::{bounded_vec, read_u32_le, read_u64_le, safe_entry_name, try_clone_string, EntryNameError, ReadAt, SourceReadError};
use crate::guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation};

pub const HEADER_SIZE: u64 = 0x10;
pub const ENTRY_SIZE: u64 = 0x18;
pub const MAXIMUM_ENTRY_COUNT: u32 = 0x1_0000;
pub const MAXIMUM_STRING_TABLE_SIZE: u32 = 8 * 1024 * 1024;
pub const DEFAULT_MAXIMUM_READ_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_CHUNK_BYTES: usize = 256 * 1024;
pub const MAXIMUM_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pfs0Error {
    SourceChanged,
    HeaderTooSmall,
    HeaderReadFailed,
    InvalidMagic,
    EntryCountOutOfRange,
    StringTableTooLarge,
    NameStorageLimitExceeded,
    MetadataOutOfBounds,
    EntryTableReadFailed,
    StringTableReadFailed,
    InvalidNameOffset,
    UnterminatedName,
    EmptyName,
    InvalidName,
    DuplicateName,
    FileRangeOutOfBounds,
    OverlappingFileRanges,
    EntryNotFound,
    FileTooLarge,
    FileReadFailed,
    AllocationFailure,
    MemoryPool(GuestMemoryPoolError),
    InvalidChunkSize,
    VisitorRejected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pfs0Entry {
    pub name: String,
    /// Offset relative to the archive's file-data region.
    pub offset: u64,
    pub size: u64,
}

pub struct Pfs0Archive<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    entries: Vec<Pfs0Entry>,
    data_region_offset: u64,
    data_region_size: u64,
    _memory_reservation: Option<PoolReservation>,
}

impl<'a> Pfs0Archive<'a> {
    pub fn parse(source: &'a dyn ReadAt) -> Result<Self, Pfs0Error> {
        Self::parse_inner(source, None)
    }

    /// Parse a package while charging the entry table, string table, retained
    /// entry names, duplicate-name set, and range-validation workspace to the
    /// live System pool. The lease follows the parsed archive's lifetime.
    pub fn parse_with_memory_pools(
        source: &'a dyn ReadAt,
        memory_pools: &GuestMemoryPools,
    ) -> Result<Self, Pfs0Error> {
        Self::parse_inner(source, Some(memory_pools))
    }

    fn parse_inner(
        source: &'a dyn ReadAt,
        memory_pools: Option<&GuestMemoryPools>,
    ) -> Result<Self, Pfs0Error> {
        if !source.is_stable() {
            return Err(Pfs0Error::SourceChanged);
        }
        let source_len = source.len();
        if source_len < HEADER_SIZE {
            return Err(Pfs0Error::HeaderTooSmall);
        }

        let mut header = [0u8; HEADER_SIZE as usize];
        source
            .read_exact_at(0, &mut header, source_len)
            .map_err(|error| map_read_error(error, Pfs0Error::HeaderReadFailed))?;
        if &header[..4] != b"PFS0" {
            return Err(Pfs0Error::InvalidMagic);
        }

        let entry_count = read_u32_le(&header[4..8]);
        let string_table_size = read_u32_le(&header[8..12]);
        if entry_count > MAXIMUM_ENTRY_COUNT {
            return Err(Pfs0Error::EntryCountOutOfRange);
        }
        if string_table_size > MAXIMUM_STRING_TABLE_SIZE {
            return Err(Pfs0Error::StringTableTooLarge);
        }

        let entry_table_size = u64::from(entry_count)
            .checked_mul(ENTRY_SIZE)
            .ok_or(Pfs0Error::MetadataOutOfBounds)?;
        let string_table_offset = HEADER_SIZE
            .checked_add(entry_table_size)
            .ok_or(Pfs0Error::MetadataOutOfBounds)?;
        if entry_table_size > source_len - HEADER_SIZE
            || u64::from(string_table_size) > source_len.saturating_sub(string_table_offset)
        {
            return Err(Pfs0Error::MetadataOutOfBounds);
        }
        let data_region_offset = string_table_offset
            .checked_add(u64::from(string_table_size))
            .ok_or(Pfs0Error::MetadataOutOfBounds)?;
        let data_region_size = source_len - data_region_offset;

        let count = entry_count as usize;

        // Admit the complete parser workspace before allocating any raw tables,
        // retained entry metadata, duplicate-name keys or range-validation data.
        // The reservation follows the archive for its full lifetime.
        let memory_reservation = match memory_pools {
            Some(pools) => {
                let count_bytes = u64::from(entry_count);
                let retained_entry_bytes = count_bytes
                    .checked_mul(core::mem::size_of::<Pfs0Entry>() as u64)
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                let range_workspace_bytes = count_bytes
                    .checked_mul(core::mem::size_of::<(u64, u64)>() as u64)
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                let name_offset_workspace_bytes = count_bytes
                    .checked_mul(core::mem::size_of::<usize>() as u64)
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                // One cloned String lives in the duplicate-name HashSet. The
                // extra 64 bytes per entry conservatively cover its hash-table
                // bucket/control metadata and spare capacity.
                let duplicate_name_bytes = count_bytes
                    .checked_mul((core::mem::size_of::<String>() as u64) + 64)
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                // The raw string table plus the retained entry names and the
                // temporary duplicate-name copies can each be as large as the
                // complete bounded input string table.
                let string_storage_bytes = u64::from(string_table_size)
                    .checked_mul(3)
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                let reserve_bytes = entry_table_size
                    .checked_add(retained_entry_bytes)
                    .and_then(|value| value.checked_add(range_workspace_bytes))
                    .and_then(|value| value.checked_add(name_offset_workspace_bytes))
                    .and_then(|value| value.checked_add(duplicate_name_bytes))
                    .and_then(|value| value.checked_add(string_storage_bytes))
                    .ok_or(Pfs0Error::MetadataOutOfBounds)?;
                if reserve_bytes == 0 {
                    None
                } else {
                    Some(pools.reserve_system_temporary(reserve_bytes)
                        .map_err(Pfs0Error::MemoryPool)?)
                }
            }
            None => None,
        };

        let entry_table_len = usize::try_from(entry_table_size)
            .map_err(|_| Pfs0Error::MetadataOutOfBounds)?;
        let mut raw_entries = bounded_vec(entry_table_len)
            .map_err(|_| Pfs0Error::AllocationFailure)?;
        let mut strings = bounded_vec(string_table_size as usize)
            .map_err(|_| Pfs0Error::AllocationFailure)?;

        if !raw_entries.is_empty() {
            source
                .read_exact_at(HEADER_SIZE, &mut raw_entries, source_len)
                .map_err(|error| map_read_error(error, Pfs0Error::EntryTableReadFailed))?;
        }
        if !strings.is_empty() {
            source
                .read_exact_at(string_table_offset, &mut strings, source_len)
                .map_err(|error| map_read_error(error, Pfs0Error::StringTableReadFailed))?;
        }

        // PFS0 offsets are attacker-controlled and may point into the middle
        // of another string. Bound the aggregate cloned name bytes before
        // allocation, but sort offsets so terminator discovery is linear in the
        // string-table size rather than rescanning every suffix independently.
        let mut name_offsets = Vec::new();
        name_offsets
            .try_reserve_exact(count)
            .map_err(|_| Pfs0Error::AllocationFailure)?;
        for index in 0..count {
            let raw_offset = index * ENTRY_SIZE as usize;
            let raw = &raw_entries[raw_offset..raw_offset + ENTRY_SIZE as usize];
            let name_offset = read_u32_le(&raw[16..20]) as usize;
            if name_offset >= strings.len() {
                return Err(Pfs0Error::InvalidNameOffset);
            }
            name_offsets.push(name_offset);
        }
        name_offsets.sort_unstable();

        let mut total_entry_name_bytes = 0usize;
        let mut terminator = 0usize;
        for name_offset in name_offsets.iter().copied() {
            if name_offset >= terminator {
                terminator = name_offset;
                while terminator < strings.len() && strings[terminator] != 0 {
                    terminator += 1;
                }
            }
            if terminator == strings.len() {
                return Err(Pfs0Error::UnterminatedName);
            }
            let name_length = terminator - name_offset;
            if name_length == 0 {
                return Err(Pfs0Error::EmptyName);
            }
            total_entry_name_bytes = total_entry_name_bytes
                .checked_add(name_length)
                .ok_or(Pfs0Error::NameStorageLimitExceeded)?;
            if total_entry_name_bytes > strings.len() {
                return Err(Pfs0Error::NameStorageLimitExceeded);
            }
        }
        drop(name_offsets);

        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| Pfs0Error::AllocationFailure)?;
        let mut names = HashSet::new();
        names.try_reserve(count).map_err(|_| Pfs0Error::AllocationFailure)?;
        let mut ranges = Vec::<(u64, u64)>::new();
        ranges.try_reserve_exact(count).map_err(|_| Pfs0Error::AllocationFailure)?;

        for index in 0..count {
            let raw_offset = index * ENTRY_SIZE as usize;
            let raw = &raw_entries[raw_offset..raw_offset + ENTRY_SIZE as usize];
            let file_offset = read_u64_le(&raw[0..8]);
            let file_size = read_u64_le(&raw[8..16]);
            let name_offset = read_u32_le(&raw[16..20]) as usize;

            if name_offset >= strings.len() {
                return Err(Pfs0Error::InvalidNameOffset);
            }
            let name_end = strings[name_offset..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|relative| name_offset + relative)
                .ok_or(Pfs0Error::UnterminatedName)?;
            if name_end == name_offset {
                return Err(Pfs0Error::EmptyName);
            }
            let name = safe_entry_name(&strings[name_offset..name_end]).map_err(|error| {
                match error {
                    EntryNameError::Invalid => Pfs0Error::InvalidName,
                    EntryNameError::AllocationFailure => Pfs0Error::AllocationFailure,
                }
            })?;
            let duplicate_key = try_clone_string(&name)
                .map_err(|_| Pfs0Error::AllocationFailure)?;
            if !names.insert(duplicate_key) {
                return Err(Pfs0Error::DuplicateName);
            }

            if file_offset > data_region_size
                || file_size > data_region_size - file_offset
            {
                return Err(Pfs0Error::FileRangeOutOfBounds);
            }
            if file_size != 0 {
                let end = file_offset.checked_add(file_size)
                    .ok_or(Pfs0Error::FileRangeOutOfBounds)?;
                ranges.push((file_offset, end));
            }
            entries.push(Pfs0Entry { name, offset: file_offset, size: file_size });
        }

        ranges.sort_unstable_by_key(|range| (range.0, range.1));
        for pair in ranges.windows(2) {
            if pair[1].0 < pair[0].1 {
                return Err(Pfs0Error::OverlappingFileRanges);
            }
        }
        if !source.is_stable() || source.len() != source_len {
            return Err(Pfs0Error::SourceChanged);
        }

        Ok(Self {
            source,
            source_len,
            entries,
            data_region_offset,
            data_region_size,
            _memory_reservation: memory_reservation,
        })
    }

    pub fn entries(&self) -> &[Pfs0Entry] {
        &self.entries
    }

    pub fn find_entry(&self, name: &str) -> Option<&Pfs0Entry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    pub fn data_region_offset(&self) -> u64 {
        self.data_region_offset
    }

    pub fn data_region_size(&self) -> u64 {
        self.data_region_size
    }

    pub fn parsed_source_len(&self) -> u64 {
        self.source_len
    }

    pub fn is_source(&self, source: &dyn ReadAt) -> bool {
        core::ptr::eq(self.source, source)
    }

    pub fn entry_source(&self, name: &str) -> Result<Pfs0EntrySource<'a>, Pfs0Error> {
        let entry = self.find_entry(name).ok_or(Pfs0Error::EntryNotFound)?;
        let absolute_offset = self.data_region_offset
            .checked_add(entry.offset)
            .ok_or(Pfs0Error::FileRangeOutOfBounds)?;
        if absolute_offset > self.source_len
            || entry.size > self.source_len - absolute_offset
        {
            return Err(Pfs0Error::FileRangeOutOfBounds);
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(Pfs0Error::SourceChanged);
        }
        Ok(Pfs0EntrySource {
            source: self.source,
            source_len: self.source_len,
            absolute_offset,
            entry_size: entry.size,
        })
    }

    /// Materialize an entry only when it is below the caller's explicit size cap.
    pub fn read_entry(
        &self,
        name: &str,
        maximum_bytes: u64,
    ) -> Result<Vec<u8>, Pfs0Error> {
        let view = self.entry_source(name)?;
        if view.entry_size > maximum_bytes || view.entry_size > usize::MAX as u64 {
            return Err(Pfs0Error::FileTooLarge);
        }
        let mut output = bounded_vec(view.entry_size as usize)
            .map_err(|_| Pfs0Error::AllocationFailure)?;
        view.read_at(0, &mut output).map_err(|error| {
            map_read_error(error, Pfs0Error::FileReadFailed)
        })?;
        Ok(output)
    }

    /// Streams an entry through a bounded reusable buffer.
    /// The visitor receives (chunk bytes, entry-relative offset).
    pub fn for_each_entry_chunk<F>(
        &self,
        name: &str,
        chunk_bytes: usize,
        mut visitor: F,
    ) -> Result<(), Pfs0Error>
    where
        F: FnMut(&[u8], u64) -> bool,
    {
        if chunk_bytes == 0 || chunk_bytes > MAXIMUM_CHUNK_BYTES {
            return Err(Pfs0Error::InvalidChunkSize);
        }
        let view = self.entry_source(name)?;
        if view.entry_size == 0 {
            return Ok(());
        }
        let buffer_size = usize::try_from(view.entry_size.min(chunk_bytes as u64))
            .map_err(|_| Pfs0Error::FileTooLarge)?;
        let mut buffer = bounded_vec(buffer_size)
            .map_err(|_| Pfs0Error::AllocationFailure)?;
        let mut consumed = 0u64;

        while consumed < view.entry_size {
            let amount = usize::try_from((view.entry_size - consumed).min(chunk_bytes as u64))
                .map_err(|_| Pfs0Error::FileTooLarge)?;
            view.read_at(consumed, &mut buffer[..amount])
                .map_err(|error| map_read_error(error, Pfs0Error::FileReadFailed))?;
            if !visitor(&buffer[..amount], consumed) {
                return Err(Pfs0Error::VisitorRejected);
            }
            consumed += amount as u64;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Pfs0EntrySource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    absolute_offset: u64,
    entry_size: u64,
}

impl Pfs0EntrySource<'_> {
    pub fn len(&self) -> u64 {
        if self.is_stable() { self.entry_size } else { 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.entry_size == 0
    }

    pub fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    pub fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        <Self as ReadAt>::read_exact_at(self, offset, output, self.entry_size)
    }
}

impl ReadAt for Pfs0EntrySource<'_> {
    fn len(&self) -> u64 {
        Pfs0EntrySource::len(self)
    }

    fn is_stable(&self) -> bool {
        Pfs0EntrySource::is_stable(self)
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        Pfs0EntrySource::read_at(self, offset, output)
    }

    /// Translate an entry-relative exact read directly to the wrapped source.
    /// The wrapped source already performs its own before/after identity check,
    /// so the generic trait wrapper would only repeat metadata queries here.
    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.entry_size {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.entry_size || requested > self.entry_size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.absolute_offset.checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source_len)
    }
}

fn map_read_error(error: SourceReadError, fallback: Pfs0Error) -> Pfs0Error {
    match error {
        SourceReadError::SourceChanged => Pfs0Error::SourceChanged,
        SourceReadError::OutOfBounds | SourceReadError::ReadFailed => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn make_archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut raw_entries = Vec::new();
        let mut data = Vec::new();
        for (name, bytes) in entries {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
            raw_entries.extend_from_slice(&(data.len() as u64).to_le_bytes());
            raw_entries.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            raw_entries.extend_from_slice(&name_offset.to_le_bytes());
            raw_entries.extend_from_slice(&0u32.to_le_bytes());
            data.extend_from_slice(bytes);
        }
        let mut archive = Vec::new();
        archive.extend_from_slice(b"PFS0");
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        archive.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        archive.extend_from_slice(&raw_entries);
        archive.extend_from_slice(&strings);
        archive.extend_from_slice(&data);
        archive
    }

    #[test]
    fn pool_aware_parse_charges_metadata_until_archive_drop() {
        let bytes = make_archive(&[("first.nca", b"one"), ("second.nca", b"two-two")]);
        let source = SliceSource::new(&bytes);
        let plan = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            256 * 1024 * 1024,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let before = pools.snapshot().system_core_used_bytes;
        let archive = Pfs0Archive::parse_with_memory_pools(&source, &pools).unwrap();
        let reserved = pools.snapshot().system_core_used_bytes - before;
        assert!(reserved > 0);
        assert_eq!(archive.entries().len(), 2);
        drop(archive);
        assert_eq!(pools.snapshot().system_core_used_bytes, before);
    }

    #[test]
    fn pool_exhaustion_rejects_pfs0_metadata_before_materialization() {
        let bytes = make_archive(&[("first.nca", b"one")]);
        let source = SliceSource::new(&bytes);
        let plan = crate::guest_memory_pools::GuestMemoryPoolPlan::calculate(
            256 * 1024 * 1024,
            crate::guest_memory_pools::APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let system_limit = pools.snapshot().system_core_limit_bytes;
        let _occupied = pools.reserve_system_temporary(system_limit).unwrap();
        assert!(matches!(
            Pfs0Archive::parse_with_memory_pools(&source, &pools),
            Err(Pfs0Error::MemoryPool(GuestMemoryPoolError::PoolExhausted))
        ));
    }

    #[test]
    fn parses_entries_and_reads_them_without_copying_archive() {
        let bytes = make_archive(&[("first.nca", b"one"), ("second.nca", b"two-two")]);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        assert_eq!(archive.entries().len(), 2);
        assert_eq!(archive.find_entry("second.nca").unwrap().size, 7);
        assert_eq!(archive.read_entry("first.nca", 16).unwrap(), b"one");
        let view = archive.entry_source("second.nca").unwrap();
        let mut output = [0u8; 7];
        view.read_at(0, &mut output).unwrap();
        assert_eq!(&output, b"two-two");
    }

    #[test]
    fn streams_large_entries_in_bounded_chunks() {
        let data = vec![0x5au8; 600_000];
        let bytes = make_archive(&[("content.nca", &data)]);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        let mut total = 0usize;
        archive.for_each_entry_chunk("content.nca", 128 * 1024, |chunk, offset| {
            assert_eq!(offset as usize, total);
            assert!(chunk.len() <= 128 * 1024);
            total += chunk.len();
            true
        }).unwrap();
        assert_eq!(total, data.len());
    }

    #[test]
    fn rejects_invalid_names_duplicates_and_overlapping_ranges() {
        let traversal = make_archive(&[("../outside", b"x")]);
        assert_eq!(Pfs0Archive::parse(&SliceSource::new(&traversal)).err(), Some(Pfs0Error::InvalidName));

        let duplicate = make_archive(&[("same.nca", b"x"), ("same.nca", b"y")]);
        assert_eq!(Pfs0Archive::parse(&SliceSource::new(&duplicate)).err(), Some(Pfs0Error::DuplicateName));

        let mut overlap = make_archive(&[("one", b"1234"), ("two", b"5678")]);
        let second_offset = HEADER_SIZE as usize + ENTRY_SIZE as usize;
        overlap[second_offset..second_offset + 8].copy_from_slice(&2u64.to_le_bytes());
        assert_eq!(Pfs0Archive::parse(&SliceSource::new(&overlap)).err(), Some(Pfs0Error::OverlappingFileRanges));
    }

    #[test]
    fn rejects_overlapping_name_offsets_that_amplify_retained_storage() {
        // Both names are distinct, valid suffixes of one four-byte string
        // table. Their combined cloned storage exceeds the original table.
        let mut archive = Vec::new();
        archive.extend_from_slice(b"PFS0");
        archive.extend_from_slice(&2u32.to_le_bytes());
        archive.extend_from_slice(&4u32.to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        for name_offset in [0u32, 1u32] {
            archive.extend_from_slice(&0u64.to_le_bytes());
            archive.extend_from_slice(&0u64.to_le_bytes());
            archive.extend_from_slice(&name_offset.to_le_bytes());
            archive.extend_from_slice(&0u32.to_le_bytes());
        }
        archive.extend_from_slice(&[b'a', b'b', b'c', 0]);
        assert_eq!(
            Pfs0Archive::parse(&SliceSource::new(&archive)).err(),
            Some(Pfs0Error::NameStorageLimitExceeded),
        );
    }

    #[test]
    fn rejects_truncated_metadata_and_out_of_range_data() {
        assert_eq!(Pfs0Archive::parse(&SliceSource::new(b"PFS0")).err(), Some(Pfs0Error::HeaderTooSmall));

        let mut out_of_range = make_archive(&[("broken.nca", b"x")]);
        let data_offset = HEADER_SIZE as usize;
        out_of_range[data_offset..data_offset + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Pfs0Archive::parse(&SliceSource::new(&out_of_range)).err(), Some(Pfs0Error::FileRangeOutOfBounds));
    }

    #[test]
    fn enforces_explicit_materialization_limit_and_chunk_bounds() {
        let bytes = make_archive(&[("large.nca", b"123456")]);
        let source = SliceSource::new(&bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        assert_eq!(archive.read_entry("large.nca", 5), Err(Pfs0Error::FileTooLarge));
        assert_eq!(archive.for_each_entry_chunk("large.nca", 0, |_, _| true), Err(Pfs0Error::InvalidChunkSize));
        assert_eq!(archive.for_each_entry_chunk("missing", 1024, |_, _| true), Err(Pfs0Error::EntryNotFound));
    }
}


#[cfg(test)]
mod metadata_allocation_tests {
    use super::*;

    #[test]
    fn rejects_excessive_entry_count_and_string_table_before_allocating() {
        let mut header = [0u8; HEADER_SIZE as usize];
        header[..4].copy_from_slice(b"PFS0");
        header[4..8].copy_from_slice(&(MAXIMUM_ENTRY_COUNT + 1).to_le_bytes());
        assert_eq!(
            Pfs0Archive::parse(&super::super::SliceSource::new(&header)).err(),
            Some(Pfs0Error::EntryCountOutOfRange)
        );

        header[4..8].copy_from_slice(&0u32.to_le_bytes());
        header[8..12].copy_from_slice(&(MAXIMUM_STRING_TABLE_SIZE + 1).to_le_bytes());
        assert_eq!(
            Pfs0Archive::parse(&super::super::SliceSource::new(&header)).err(),
            Some(Pfs0Error::StringTableTooLarge)
        );
    }
}
