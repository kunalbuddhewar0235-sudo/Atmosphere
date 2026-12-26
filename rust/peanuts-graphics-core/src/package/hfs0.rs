//! Read-only, bounded HFS0 archive parser with streaming SHA-256 verification.

use std::collections::HashSet;

use super::{
    bounded_vec, read_u32_le, read_u64_le, safe_entry_name, try_clone_string, EntryNameError, ReadAt, SourceReadError,
    PREFERRED_STORAGE_IO_CHUNK_BYTES,
};
use crate::sha256::Sha256;

pub const HEADER_SIZE: u64 = 0x10;
pub const ENTRY_SIZE: u64 = 0x40;
pub const MAXIMUM_ENTRY_COUNT: u32 = 0x1_0000;
pub const MAXIMUM_STRING_TABLE_SIZE: u32 = 8 * 1024 * 1024;
pub const MAXIMUM_HASH_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_CHUNK_BYTES: usize = PREFERRED_STORAGE_IO_CHUNK_BYTES;
pub const MAXIMUM_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hfs0Error {
    SourceChanged,
    HeaderTooSmall,
    HeaderReadFailed,
    InvalidMagic,
    EntryCountOutOfRange,
    StringTableTooLarge,
    MetadataOutOfBounds,
    EntryTableReadFailed,
    StringTableReadFailed,
    InvalidNameOffset,
    UnterminatedName,
    EmptyName,
    InvalidName,
    DuplicateName,
    FileRangeOutOfBounds,
    HashedRangeExceedsEntry,
    OverlappingFileRanges,
    EntryNotFound,
    WrongArchiveSource,
    InvalidChunkSize,
    HashRegionTooLarge,
    HashReadFailed,
    HashMismatch,
    AllocationFailure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hfs0Entry {
    pub name: String,
    /// Offset relative to the archive's raw-file-data region.
    pub offset: u64,
    pub size: u64,
    pub hashed_size: u32,
    pub hash: [u8; 32],
}

pub struct Hfs0Archive<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    entries: Vec<Hfs0Entry>,
    data_region_offset: u64,
    data_region_size: u64,
}

impl<'a> Hfs0Archive<'a> {
    pub fn parse(source: &'a dyn ReadAt) -> Result<Self, Hfs0Error> {
        if !source.is_stable() {
            return Err(Hfs0Error::SourceChanged);
        }
        let source_len = source.len();
        if source_len < HEADER_SIZE {
            return Err(Hfs0Error::HeaderTooSmall);
        }

        let mut header = [0u8; HEADER_SIZE as usize];
        source.read_exact_at(0, &mut header, source_len)
            .map_err(|error| map_read_error(error, Hfs0Error::HeaderReadFailed))?;
        if &header[..4] != b"HFS0" {
            return Err(Hfs0Error::InvalidMagic);
        }

        let entry_count = read_u32_le(&header[4..8]);
        let string_table_size = read_u32_le(&header[8..12]);
        if entry_count > MAXIMUM_ENTRY_COUNT {
            return Err(Hfs0Error::EntryCountOutOfRange);
        }
        if string_table_size > MAXIMUM_STRING_TABLE_SIZE {
            return Err(Hfs0Error::StringTableTooLarge);
        }

        let entry_table_size = u64::from(entry_count)
            .checked_mul(ENTRY_SIZE)
            .ok_or(Hfs0Error::MetadataOutOfBounds)?;
        let string_table_offset = HEADER_SIZE
            .checked_add(entry_table_size)
            .ok_or(Hfs0Error::MetadataOutOfBounds)?;
        if entry_table_size > source_len - HEADER_SIZE
            || u64::from(string_table_size) > source_len.saturating_sub(string_table_offset)
        {
            return Err(Hfs0Error::MetadataOutOfBounds);
        }
        let data_region_offset = string_table_offset
            .checked_add(u64::from(string_table_size))
            .ok_or(Hfs0Error::MetadataOutOfBounds)?;
        let data_region_size = source_len - data_region_offset;

        let table_len = usize::try_from(entry_table_size)
            .map_err(|_| Hfs0Error::MetadataOutOfBounds)?;
        let mut raw_entries = bounded_vec(table_len)
            .map_err(|_| Hfs0Error::AllocationFailure)?;
        let mut strings = bounded_vec(string_table_size as usize)
            .map_err(|_| Hfs0Error::AllocationFailure)?;

        if !raw_entries.is_empty() {
            source.read_exact_at(HEADER_SIZE, &mut raw_entries, source_len)
                .map_err(|error| map_read_error(error, Hfs0Error::EntryTableReadFailed))?;
        }
        if !strings.is_empty() {
            source.read_exact_at(string_table_offset, &mut strings, source_len)
                .map_err(|error| map_read_error(error, Hfs0Error::StringTableReadFailed))?;
        }

        let count = entry_count as usize;
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| Hfs0Error::AllocationFailure)?;
        let mut names = HashSet::new();
        names.try_reserve(count).map_err(|_| Hfs0Error::AllocationFailure)?;
        let mut ranges = Vec::<(u64, u64)>::new();
        ranges.try_reserve_exact(count).map_err(|_| Hfs0Error::AllocationFailure)?;

        for index in 0..count {
            let raw_offset = index * ENTRY_SIZE as usize;
            let raw = &raw_entries[raw_offset..raw_offset + ENTRY_SIZE as usize];
            let file_offset = read_u64_le(&raw[0..8]);
            let file_size = read_u64_le(&raw[8..16]);
            let name_offset = read_u32_le(&raw[16..20]) as usize;
            let hashed_size = read_u32_le(&raw[20..24]);

            if name_offset >= strings.len() {
                return Err(Hfs0Error::InvalidNameOffset);
            }
            let name_end = strings[name_offset..]
                .iter()
                .position(|byte| *byte == 0)
                .map(|relative| name_offset + relative)
                .ok_or(Hfs0Error::UnterminatedName)?;
            if name_end == name_offset {
                return Err(Hfs0Error::EmptyName);
            }
            let name = safe_entry_name(&strings[name_offset..name_end]).map_err(|error| {
                match error {
                    EntryNameError::Invalid => Hfs0Error::InvalidName,
                    EntryNameError::AllocationFailure => Hfs0Error::AllocationFailure,
                }
            })?;
            let duplicate_key = try_clone_string(&name)
                .map_err(|_| Hfs0Error::AllocationFailure)?;
            if !names.insert(duplicate_key) {
                return Err(Hfs0Error::DuplicateName);
            }

            if file_offset > data_region_size
                || file_size > data_region_size - file_offset
            {
                return Err(Hfs0Error::FileRangeOutOfBounds);
            }
            if u64::from(hashed_size) > file_size {
                return Err(Hfs0Error::HashedRangeExceedsEntry);
            }
            if file_size != 0 {
                let end = file_offset.checked_add(file_size)
                    .ok_or(Hfs0Error::FileRangeOutOfBounds)?;
                ranges.push((file_offset, end));
            }

            let mut hash = [0u8; 32];
            hash.copy_from_slice(&raw[0x20..0x40]);
            entries.push(Hfs0Entry {
                name,
                offset: file_offset,
                size: file_size,
                hashed_size,
                hash,
            });
        }

        ranges.sort_unstable_by_key(|range| (range.0, range.1));
        for pair in ranges.windows(2) {
            if pair[1].0 < pair[0].1 {
                return Err(Hfs0Error::OverlappingFileRanges);
            }
        }
        if !source.is_stable() || source.len() != source_len {
            return Err(Hfs0Error::SourceChanged);
        }

        Ok(Self {
            source,
            source_len,
            entries,
            data_region_offset,
            data_region_size,
        })
    }

    pub fn entries(&self) -> &[Hfs0Entry] {
        &self.entries
    }

    pub fn find_entry(&self, name: &str) -> Option<&Hfs0Entry> {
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

    pub fn entry_source(&self, name: &str) -> Result<Hfs0EntrySource<'a>, Hfs0Error> {
        let entry = self.find_entry(name).ok_or(Hfs0Error::EntryNotFound)?;
        let absolute_offset = self.data_region_offset
            .checked_add(entry.offset)
            .ok_or(Hfs0Error::FileRangeOutOfBounds)?;
        if absolute_offset > self.source_len
            || entry.size > self.source_len - absolute_offset
        {
            return Err(Hfs0Error::FileRangeOutOfBounds);
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(Hfs0Error::SourceChanged);
        }
        Ok(Hfs0EntrySource {
            source: self.source,
            source_len: self.source_len,
            absolute_offset,
            entry_size: entry.size,
        })
    }

    /// Verify SHA-256 over exactly the entry's declared hashed prefix.
    pub fn verify_entry_hash(
        &self,
        name: &str,
        chunk_bytes: usize,
    ) -> Result<u64, Hfs0Error> {
        if chunk_bytes == 0 || chunk_bytes > MAXIMUM_CHUNK_BYTES {
            return Err(Hfs0Error::InvalidChunkSize);
        }
        let entry = self.find_entry(name).ok_or(Hfs0Error::EntryNotFound)?;
        if u64::from(entry.hashed_size) > entry.size {
            return Err(Hfs0Error::HashedRangeExceedsEntry);
        }
        if u64::from(entry.hashed_size) > MAXIMUM_HASH_BYTES {
            return Err(Hfs0Error::HashRegionTooLarge);
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(Hfs0Error::SourceChanged);
        }

        let view = self.entry_source(name)?;
        let total = u64::from(entry.hashed_size);
        let buffer_len = usize::try_from(total.min(chunk_bytes as u64))
            .map_err(|_| Hfs0Error::HashRegionTooLarge)?;
        let mut buffer = bounded_vec(buffer_len)
            .map_err(|_| Hfs0Error::AllocationFailure)?;
        let mut hasher = Sha256::new();
        let mut consumed = 0u64;

        while consumed < total {
            let amount = usize::try_from((total - consumed).min(chunk_bytes as u64))
                .map_err(|_| Hfs0Error::HashRegionTooLarge)?;
            view.read_at(consumed, &mut buffer[..amount])
                .map_err(|error| map_read_error(error, Hfs0Error::HashReadFailed))?;
            hasher.update(&buffer[..amount]);
            consumed += amount as u64;
        }

        let calculated = hasher.finalize();
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(Hfs0Error::SourceChanged);
        }
        if !constant_time_equal(&calculated, &entry.hash) {
            return Err(Hfs0Error::HashMismatch);
        }
        Ok(consumed)
    }
}

#[derive(Clone, Copy)]
pub struct Hfs0EntrySource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    absolute_offset: u64,
    entry_size: u64,
}

impl Hfs0EntrySource<'_> {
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

impl ReadAt for Hfs0EntrySource<'_> {
    fn len(&self) -> u64 {
        Hfs0EntrySource::len(self)
    }

    fn is_stable(&self) -> bool {
        Hfs0EntrySource::is_stable(self)
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        Hfs0EntrySource::read_at(self, offset, output)
    }

    /// Translate an entry-relative exact read to the archive source. The
    /// underlying ReadAt owns the before/after file identity checks, so the
    /// generic wrapper's duplicate per-chunk metadata queries are unnecessary.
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

fn constant_time_equal(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    let mut difference = 0u8;
    for index in 0..32 {
        difference |= lhs[index] ^ rhs[index];
    }
    difference == 0
}

fn map_read_error(error: SourceReadError, fallback: Hfs0Error) -> Hfs0Error {
    match error {
        SourceReadError::SourceChanged => Hfs0Error::SourceChanged,
        SourceReadError::OutOfBounds | SourceReadError::ReadFailed => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{package::SliceSource, sha256::digest};

    fn make_archive(name: &str, data: &[u8], hashed_size: usize) -> Vec<u8> {
        make_archive_entries(&[(name, data, hashed_size)])
    }

    fn make_archive_entries(entries: &[(&str, &[u8], usize)]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut raw_entries = Vec::new();
        let mut data_region = Vec::new();
        for (name, data, hashed_size) in entries {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);

            let offset = data_region.len() as u64;
            raw_entries.extend_from_slice(&offset.to_le_bytes());
            raw_entries.extend_from_slice(&(data.len() as u64).to_le_bytes());
            raw_entries.extend_from_slice(&name_offset.to_le_bytes());
            raw_entries.extend_from_slice(&(*hashed_size as u32).to_le_bytes());
            raw_entries.extend_from_slice(&[0u8; 8]);
            raw_entries.extend_from_slice(&digest(&data[..*hashed_size]));
            data_region.extend_from_slice(data);
        }

        let mut archive = Vec::new();
        archive.extend_from_slice(b"HFS0");
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        archive.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        archive.extend_from_slice(&raw_entries);
        archive.extend_from_slice(&strings);
        archive.extend_from_slice(&data_region);
        archive
    }

    #[test]
    fn parses_entries_and_verifies_declared_hash_prefix() {
        let bytes = make_archive("program.nca", b"abcdef", 4);
        let source = SliceSource::new(&bytes);
        let archive = Hfs0Archive::parse(&source).unwrap();
        assert_eq!(archive.entries().len(), 1);
        assert_eq!(archive.entries()[0].hashed_size, 4);
        assert_eq!(archive.verify_entry_hash("program.nca", 2), Ok(4));
        let view = archive.entry_source("program.nca").unwrap();
        let mut data = [0u8; 6];
        view.read_at(0, &mut data).unwrap();
        assert_eq!(&data, b"abcdef");
    }

    #[test]
    fn rejects_hash_mismatch_and_invalid_hash_sizes() {
        let mut bytes = make_archive("bad.nca", b"payload", 7);
        let digest_offset = HEADER_SIZE as usize + ENTRY_SIZE as usize - 32;
        bytes[digest_offset] ^= 0x80;
        let source = SliceSource::new(&bytes);
        let archive = Hfs0Archive::parse(&source).unwrap();
        assert_eq!(archive.verify_entry_hash("bad.nca", 1024), Err(Hfs0Error::HashMismatch));

        let mut invalid = make_archive("bad.nca", b"x", 1);
        let hashed_size_offset = HEADER_SIZE as usize + 20;
        invalid[hashed_size_offset..hashed_size_offset + 4]
            .copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(Hfs0Archive::parse(&SliceSource::new(&invalid)).err(), Some(Hfs0Error::HashedRangeExceedsEntry));
    }

    #[test]
    fn rejects_duplicate_names_overlapping_ranges_and_invalid_chunk_sizes() {
        let duplicate = make_archive_entries(&[("same", b"x", 1), ("same", b"y", 1)]);
        assert_eq!(
            Hfs0Archive::parse(&SliceSource::new(&duplicate)).err(),
            Some(Hfs0Error::DuplicateName)
        );

        let mut overlap = make_archive_entries(&[("first", b"x", 1), ("second", b"y", 1)]);
        let second_entry = HEADER_SIZE as usize + ENTRY_SIZE as usize;
        overlap[second_entry..second_entry + 8].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(
            Hfs0Archive::parse(&SliceSource::new(&overlap)).err(),
            Some(Hfs0Error::OverlappingFileRanges)
        );

        let one = make_archive("same", b"abc", 3);
        let source = SliceSource::new(&one);
        let archive = Hfs0Archive::parse(&source).unwrap();
        assert_eq!(
            archive.verify_entry_hash("same", 0),
            Err(Hfs0Error::InvalidChunkSize)
        );

        let mut out_of_range = make_archive("bad", b"x", 1);
        out_of_range[HEADER_SIZE as usize..HEADER_SIZE as usize + 8]
            .copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(
            Hfs0Archive::parse(&SliceSource::new(&out_of_range)).err(),
            Some(Hfs0Error::FileRangeOutOfBounds)
        );
    }

    #[test]
    fn empty_hash_region_uses_sha256_of_empty_input() {
        let bytes = make_archive("empty-hash", b"payload", 0);
        let source = SliceSource::new(&bytes);
        let archive = Hfs0Archive::parse(&source).unwrap();
        assert_eq!(archive.verify_entry_hash("empty-hash", 256), Ok(0));
    }
}


#[cfg(test)]
mod metadata_allocation_tests {
    use super::*;

    #[test]
    fn rejects_excessive_entry_count_and_string_table_before_allocating() {
        let mut header = [0u8; HEADER_SIZE as usize];
        header[..4].copy_from_slice(b"HFS0");
        header[4..8].copy_from_slice(&(MAXIMUM_ENTRY_COUNT + 1).to_le_bytes());
        assert_eq!(
            Hfs0Archive::parse(&super::super::SliceSource::new(&header)).err(),
            Some(Hfs0Error::EntryCountOutOfRange)
        );

        header[4..8].copy_from_slice(&0u32.to_le_bytes());
        header[8..12].copy_from_slice(&(MAXIMUM_STRING_TABLE_SIZE + 1).to_le_bytes());
        assert_eq!(
            Hfs0Archive::parse(&super::super::SliceSource::new(&header)).err(),
            Some(Hfs0Error::StringTableTooLarge)
        );
    }
}
