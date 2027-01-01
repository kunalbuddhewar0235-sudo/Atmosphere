//! Bounded, read-only Nintendo Switch RomFS parser and layered file view.
//!
//! RomFS metadata is traversed by validated relative offsets. The parser does
//! not trust hash-chain links or allocate tables proportional to declared
//! file sizes. File data remains a random-access view over the authenticated
//! NCA data source supplied by the caller.

use crate::package::{ReadAt, SourceReadError};
use std::path::Path;

pub const ROMFS_HEADER_SIZE: u64 = 0x50;
pub const ROMFS_DIRECTORY_RECORD_SIZE: u64 = 0x18;
pub const ROMFS_FILE_RECORD_SIZE: u64 = 0x20;
pub const ROMFS_NO_ENTRY: u32 = u32::MAX;
pub const MAX_ROMFS_NAME_BYTES: u32 = 0x1000;
pub const MAX_ROMFS_PATH_BYTES: usize = 0x10000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RomFsError {
    SourceChanged,
    HeaderTooSmall,
    InvalidHeaderSize,
    RegionOutOfBounds,
    OverlappingMetadataRegions,
    EmptyDataRegion,
    MetadataRecordOutOfBounds,
    NameTooLarge,
    InvalidName,
    InvalidPath,
    DirectoryNotFound,
    FileNotFound,
    ExpectedFile,
    ExpectedDirectory,
    DirectoryCycle,
    TooManyEntries,
    AllocationFailure,
    FileTooLarge,
    DuplicateEntryName,
    SourceRead(SourceReadError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Region {
    offset: u64,
    size: u64,
}

impl Region {
    fn end(self) -> Result<u64, RomFsError> {
        self.offset.checked_add(self.size).ok_or(RomFsError::RegionOutOfBounds)
    }

    /// Tests an offset relative to this region (RomFS metadata offsets are
    /// region-relative, unlike the section's absolute offsets).
    fn contains(self, relative_offset: u64, size: u64) -> bool {
        relative_offset <= self.size
            && size <= self.size - relative_offset
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RomFsDirectory {
    pub metadata_offset: u32,
    pub parent_offset: u32,
    pub name: String,
    child_directory_offset: u32,
    child_file_offset: u32,
    sibling_offset: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RomFsFile {
    pub metadata_offset: u32,
    pub parent_offset: u32,
    pub name: String,
    pub data_offset: u64,
    pub data_size: u64,
    sibling_offset: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RomFsEntryType {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RomFsDirectoryEntry {
    pub name: String,
    pub entry_type: RomFsEntryType,
    pub file_size: u64,
}

pub struct RomFsArchive<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    directory_meta: Region,
    file_meta: Region,
    file_data: Region,
    directory_hash: Region,
    file_hash: Region,
}

fn read_exact(source: &dyn ReadAt, offset: u64, output: &mut [u8], expected_len: u64) -> Result<(), RomFsError> {
    source.read_exact_at(offset, output, expected_len).map_err(|error| match error {
        SourceReadError::SourceChanged => RomFsError::SourceChanged,
        other => RomFsError::SourceRead(other),
    })
}

fn read_u32(source: &dyn ReadAt, offset: u64, expected_len: u64) -> Result<u32, RomFsError> {
    let mut bytes = [0u8; 4];
    read_exact(source, offset, &mut bytes, expected_len)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(source: &dyn ReadAt, offset: u64, expected_len: u64) -> Result<u64, RomFsError> {
    let mut bytes = [0u8; 8];
    read_exact(source, offset, &mut bytes, expected_len)?;
    Ok(u64::from_le_bytes(bytes))
}

fn validate_region(offset: u64, size: u64, source_len: u64) -> Result<Region, RomFsError> {
    let region = Region { offset, size };
    if region.end()? > source_len || offset < ROMFS_HEADER_SIZE {
        return Err(RomFsError::RegionOutOfBounds);
    }
    Ok(region)
}

fn validate_disjoint(regions: &[Region]) -> Result<(), RomFsError> {
    let mut sorted = Vec::new();
    sorted.try_reserve_exact(regions.len()).map_err(|_| RomFsError::AllocationFailure)?;
    sorted.extend_from_slice(regions);
    sorted.sort_unstable_by_key(|region| (region.offset, region.size));
    for pair in sorted.windows(2) {
        if pair[0].end()? > pair[1].offset {
            return Err(RomFsError::OverlappingMetadataRegions);
        }
    }
    Ok(())
}

fn read_name(source: &dyn ReadAt, table: Region, record_offset: u32, name_len: u32, base_size: u64, source_len: u64) -> Result<String, RomFsError> {
    if name_len > MAX_ROMFS_NAME_BYTES {
        return Err(RomFsError::NameTooLarge);
    }
    let relative = u64::from(record_offset);
    if !table.contains(relative, base_size) {
        return Err(RomFsError::MetadataRecordOutOfBounds);
    }
    let name_offset = table.offset.checked_add(relative)
        .and_then(|value| value.checked_add(base_size))
        .ok_or(RomFsError::MetadataRecordOutOfBounds)?;
    if !table.contains(relative, base_size + u64::from(name_len)) {
        return Err(RomFsError::MetadataRecordOutOfBounds);
    }
    let length = usize::try_from(name_len).map_err(|_| RomFsError::NameTooLarge)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| RomFsError::AllocationFailure)?;
    bytes.resize(length, 0);
    if length != 0 {
        read_exact(source, name_offset, &mut bytes, source_len)?;
    }
    let name = String::from_utf8(bytes).map_err(|_| RomFsError::InvalidName)?;
    if name.contains('/') || name.contains('\\') || name.contains('\0') || name == "." || name == ".." {
        return Err(RomFsError::InvalidName);
    }
    Ok(name)
}

impl<'a> RomFsArchive<'a> {
    pub fn parse(source: &'a dyn ReadAt) -> Result<Self, RomFsError> {
        if !source.is_stable() {
            return Err(RomFsError::SourceChanged);
        }
        let source_len = source.len();
        if source_len < ROMFS_HEADER_SIZE {
            return Err(RomFsError::HeaderTooSmall);
        }

        let header_size = read_u64(source, 0, source_len)?;
        if header_size != ROMFS_HEADER_SIZE {
            return Err(RomFsError::InvalidHeaderSize);
        }
        let directory_hash = validate_region(read_u64(source, 8, source_len)?, read_u64(source, 0x10, source_len)?, source_len)?;
        let directory_meta = validate_region(read_u64(source, 0x18, source_len)?, read_u64(source, 0x20, source_len)?, source_len)?;
        let file_hash = validate_region(read_u64(source, 0x28, source_len)?, read_u64(source, 0x30, source_len)?, source_len)?;
        let file_meta = validate_region(read_u64(source, 0x38, source_len)?, read_u64(source, 0x40, source_len)?, source_len)?;
        let file_data_offset = read_u64(source, 0x48, source_len)?;
        if directory_meta.size < ROMFS_DIRECTORY_RECORD_SIZE || file_meta.size < ROMFS_FILE_RECORD_SIZE || file_data_offset > source_len {
            return Err(RomFsError::RegionOutOfBounds);
        }
        if file_data_offset == source_len {
            return Err(RomFsError::EmptyDataRegion);
        }
        let file_data = Region { offset: file_data_offset, size: source_len - file_data_offset };
        validate_disjoint(&[directory_hash, directory_meta, file_hash, file_meta, file_data])?;
        if !source.is_stable() || source.len() != source_len {
            return Err(RomFsError::SourceChanged);
        }
        let archive = Self { source, source_len, directory_meta, file_meta, file_data, directory_hash, file_hash };
        // Root directory record is always metadata offset zero.
        let root = archive.read_directory(0)?;
        if root.metadata_offset != 0 {
            return Err(RomFsError::MetadataRecordOutOfBounds);
        }
        Ok(archive)
    }

    pub fn source_len(&self) -> u64 { self.source_len }

    pub fn directory_hash_region(&self) -> (u64, u64) { (self.directory_hash.offset, self.directory_hash.size) }
    pub fn file_hash_region(&self) -> (u64, u64) { (self.file_hash.offset, self.file_hash.size) }

    pub fn read_directory(&self, metadata_offset: u32) -> Result<RomFsDirectory, RomFsError> {
        let relative = u64::from(metadata_offset);
        if metadata_offset % 4 != 0 || !self.directory_meta.contains(relative, ROMFS_DIRECTORY_RECORD_SIZE) {
            return Err(RomFsError::MetadataRecordOutOfBounds);
        }
        let record = self.directory_meta.offset.checked_add(relative).ok_or(RomFsError::MetadataRecordOutOfBounds)?;
        let parent_offset = read_u32(self.source, record, self.source_len)?;
        let sibling_offset = read_u32(self.source, record + 4, self.source_len)?;
        let child_directory_offset = read_u32(self.source, record + 8, self.source_len)?;
        let child_file_offset = read_u32(self.source, record + 12, self.source_len)?;
        let _hash_sibling_offset = read_u32(self.source, record + 16, self.source_len)?;
        let name_len = read_u32(self.source, record + 20, self.source_len)?;
        let name = read_name(self.source, self.directory_meta, metadata_offset, name_len, ROMFS_DIRECTORY_RECORD_SIZE, self.source_len)?;
        Ok(RomFsDirectory { metadata_offset, parent_offset, name, child_directory_offset, child_file_offset, sibling_offset })
    }

    pub fn read_file_metadata(&self, metadata_offset: u32) -> Result<RomFsFile, RomFsError> {
        let relative = u64::from(metadata_offset);
        if metadata_offset % 4 != 0 || !self.file_meta.contains(relative, ROMFS_FILE_RECORD_SIZE) {
            return Err(RomFsError::MetadataRecordOutOfBounds);
        }
        let record = self.file_meta.offset.checked_add(relative).ok_or(RomFsError::MetadataRecordOutOfBounds)?;
        let parent_offset = read_u32(self.source, record, self.source_len)?;
        let sibling_offset = read_u32(self.source, record + 4, self.source_len)?;
        let data_offset = read_u64(self.source, record + 8, self.source_len)?;
        let data_size = read_u64(self.source, record + 16, self.source_len)?;
        let _hash_sibling_offset = read_u32(self.source, record + 24, self.source_len)?;
        let name_len = read_u32(self.source, record + 28, self.source_len)?;
        let name = read_name(self.source, self.file_meta, metadata_offset, name_len, ROMFS_FILE_RECORD_SIZE, self.source_len)?;
        if data_offset > self.file_data.size
            || data_size > self.file_data.size - data_offset
        {
            return Err(RomFsError::RegionOutOfBounds);
        }
        Ok(RomFsFile { metadata_offset, parent_offset, name, data_offset, data_size, sibling_offset })
    }

    fn find_child_directory(&self, parent: &RomFsDirectory, name: &str) -> Result<Option<RomFsDirectory>, RomFsError> {
        let mut offset = parent.child_directory_offset;
        let mut visited = 0usize;
        let maximum = usize::try_from(self.directory_meta.size / ROMFS_DIRECTORY_RECORD_SIZE)
            .map_err(|_| RomFsError::TooManyEntries)?;
        while offset != ROMFS_NO_ENTRY {
            visited = visited.checked_add(1).ok_or(RomFsError::TooManyEntries)?;
            if visited > maximum { return Err(RomFsError::DirectoryCycle); }
            let child = self.read_directory(offset)?;
            if child.parent_offset != parent.metadata_offset { return Err(RomFsError::MetadataRecordOutOfBounds); }
            if child.name == name { return Ok(Some(child)); }
            offset = child.sibling_offset;
        }
        Ok(None)
    }

    fn find_child_file(&self, parent: &RomFsDirectory, name: &str) -> Result<Option<RomFsFile>, RomFsError> {
        let mut offset = parent.child_file_offset;
        let mut visited = 0usize;
        let maximum = usize::try_from(self.file_meta.size / ROMFS_FILE_RECORD_SIZE)
            .map_err(|_| RomFsError::TooManyEntries)?;
        while offset != ROMFS_NO_ENTRY {
            visited = visited.checked_add(1).ok_or(RomFsError::TooManyEntries)?;
            if visited > maximum { return Err(RomFsError::DirectoryCycle); }
            let file = self.read_file_metadata(offset)?;
            if file.parent_offset != parent.metadata_offset { return Err(RomFsError::MetadataRecordOutOfBounds); }
            if file.name == name { return Ok(Some(file)); }
            offset = file.sibling_offset;
        }
        Ok(None)
    }

    fn path_components(path: &str) -> Result<Vec<&str>, RomFsError> {
        if path.len() > MAX_ROMFS_PATH_BYTES || path.contains('\0') {
            return Err(RomFsError::InvalidPath);
        }
        let normalized = path.trim_matches('/');
        if normalized.is_empty() { return Ok(Vec::new()); }
        let component_count = normalized.bytes().filter(|byte| *byte == b'/').count()
            .checked_add(1).ok_or(RomFsError::InvalidPath)?;
        let mut components = Vec::new();
        components.try_reserve_exact(component_count).map_err(|_| RomFsError::AllocationFailure)?;
        for component in normalized.split('/') {
            if component.is_empty() || component == "." || component == ".." || component.contains('\\') {
                return Err(RomFsError::InvalidPath);
            }
            components.push(component);
        }
        Ok(components)
    }

    fn resolve_directory(&self, components: &[&str]) -> Result<RomFsDirectory, RomFsError> {
        let mut directory = self.read_directory(0)?;
        for component in components {
            directory = self.find_child_directory(&directory, component)?
                .ok_or(RomFsError::DirectoryNotFound)?;
        }
        Ok(directory)
    }

    pub fn entry_type(&self, path: &str) -> Result<RomFsEntryType, RomFsError> {
        let components = Self::path_components(path)?;
        let Some((name, directories)) = components.split_last() else {
            return Ok(RomFsEntryType::Directory);
        };
        let parent = self.resolve_directory(directories)?;
        let child_directory = self.find_child_directory(&parent, name)?;
        let child_file = self.find_child_file(&parent, name)?;
        match (child_directory, child_file) {
            (Some(_), Some(_)) => Err(RomFsError::DuplicateEntryName),
            (Some(_), None) => Ok(RomFsEntryType::Directory),
            (None, Some(_)) => Ok(RomFsEntryType::File),
            (None, None) => Err(RomFsError::FileNotFound),
        }
    }

    /// Enumerate direct children only. The walk is bounded by the metadata
    /// table capacity and detects cycles, invalid parent links and duplicate
    /// names instead of trusting the RomFS sibling chains.
    pub fn read_directory_path(&self, path: &str) -> Result<Vec<RomFsDirectoryEntry>, RomFsError> {
        let components = Self::path_components(path)?;
        let directory = if components.is_empty() {
            self.read_directory(0)?
        } else {
            let (name, parent_components) = components.split_last().ok_or(RomFsError::ExpectedDirectory)?;
            let parent = self.resolve_directory(parent_components)?;
            let child_directory = self.find_child_directory(&parent, name)?;
            let child_file = self.find_child_file(&parent, name)?;
            match (child_directory, child_file) {
                (Some(directory), None) => directory,
                (None, Some(_)) => return Err(RomFsError::ExpectedDirectory),
                (Some(_), Some(_)) => return Err(RomFsError::DuplicateEntryName),
                (None, None) => return Err(RomFsError::DirectoryNotFound),
            }
        };
        let mut entries = Vec::new();

        let maximum_directories = usize::try_from(
            self.directory_meta.size / ROMFS_DIRECTORY_RECORD_SIZE,
        ).map_err(|_| RomFsError::TooManyEntries)?;
        let mut offset = directory.child_directory_offset;
        let mut visited = 0usize;
        while offset != ROMFS_NO_ENTRY {
            visited = visited.checked_add(1).ok_or(RomFsError::TooManyEntries)?;
            if visited > maximum_directories {
                return Err(RomFsError::DirectoryCycle);
            }
            let child = self.read_directory(offset)?;
            if child.parent_offset != directory.metadata_offset {
                return Err(RomFsError::MetadataRecordOutOfBounds);
            }
            if entries.iter().any(|entry: &RomFsDirectoryEntry| entry.name == child.name) {
                return Err(RomFsError::DuplicateEntryName);
            }
            entries.try_reserve(1).map_err(|_| RomFsError::AllocationFailure)?;
            entries.push(RomFsDirectoryEntry {
                name: child.name,
                entry_type: RomFsEntryType::Directory,
                file_size: 0,
            });
            offset = child.sibling_offset;
        }

        let maximum_files = usize::try_from(self.file_meta.size / ROMFS_FILE_RECORD_SIZE)
            .map_err(|_| RomFsError::TooManyEntries)?;
        offset = directory.child_file_offset;
        visited = 0;
        while offset != ROMFS_NO_ENTRY {
            visited = visited.checked_add(1).ok_or(RomFsError::TooManyEntries)?;
            if visited > maximum_files {
                return Err(RomFsError::DirectoryCycle);
            }
            let file = self.read_file_metadata(offset)?;
            if file.parent_offset != directory.metadata_offset {
                return Err(RomFsError::MetadataRecordOutOfBounds);
            }
            if entries.iter().any(|entry| entry.name == file.name) {
                return Err(RomFsError::DuplicateEntryName);
            }
            entries.try_reserve(1).map_err(|_| RomFsError::AllocationFailure)?;
            entries.push(RomFsDirectoryEntry {
                name: file.name,
                entry_type: RomFsEntryType::File,
                file_size: file.data_size,
            });
            offset = file.sibling_offset;
        }

        entries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        Ok(entries)
    }

    pub fn open_file(&self, path: &str) -> Result<RomFsFileSource<'a>, RomFsError> {
        let components = Self::path_components(path)?;
        let (file_name, directories) = components.split_last().ok_or(RomFsError::ExpectedFile)?;
        let directory = self.resolve_directory(directories)?;
        let child_directory = self.find_child_directory(&directory, file_name)?;
        let file = self.find_child_file(&directory, file_name)?;
        if child_directory.is_some() && file.is_some() {
            return Err(RomFsError::DuplicateEntryName);
        }
        if child_directory.is_some() {
            return Err(RomFsError::ExpectedFile);
        }
        let file = file.ok_or(RomFsError::FileNotFound)?;
        let absolute_offset = self.file_data.offset.checked_add(file.data_offset)
            .ok_or(RomFsError::RegionOutOfBounds)?;
        Ok(RomFsFileSource { source: self.source, source_len: self.source_len, absolute_offset, file_size: file.data_size })
    }

    pub fn read_file(&self, path: &str, maximum_bytes: u64) -> Result<Vec<u8>, RomFsError> {
        let source = self.open_file(path)?;
        if source.len() > maximum_bytes || source.len() > usize::MAX as u64 {
            return Err(RomFsError::FileTooLarge);
        }
        let mut output = Vec::new();
        output.try_reserve_exact(source.len() as usize).map_err(|_| RomFsError::AllocationFailure)?;
        output.resize(source.len() as usize, 0);
        if !output.is_empty() {
            source.read_at(0, &mut output).map_err(RomFsError::SourceRead)?;
        }
        Ok(output)
    }
}

pub struct RomFsFileSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    absolute_offset: u64,
    file_size: u64,
}

impl RomFsFileSource<'_> {
    pub fn file_size(&self) -> u64 { self.file_size }
    /// Byte offset of this file within the RomFS data view.
    pub fn data_offset(&self) -> u64 { self.absolute_offset }
}

impl ReadAt for RomFsFileSource<'_> {
    fn len(&self) -> u64 {
        if self.source.is_stable() && self.source.len() == self.source_len { self.file_size } else { 0 }
    }
    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() { return Err(SourceReadError::SourceChanged); }
        let amount = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.file_size || amount > self.file_size - offset { return Err(SourceReadError::OutOfBounds); }
        let absolute = self.absolute_offset.checked_add(offset).ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source_len)?;
        if !self.is_stable() { return Err(SourceReadError::SourceChanged); }
        Ok(())
    }
}

/// Read-only overlay in ascending priority order: base, then update, then add-on.
/// The last layer that contains the exact path wins. No layer is ever modified.
pub struct RomFsOverlay<'a> {
    layers: Vec<&'a RomFsArchive<'a>>,
}

impl<'a> RomFsOverlay<'a> {
    pub fn new() -> Self { Self { layers: Vec::new() } }

    pub fn push_layer(&mut self, layer: &'a RomFsArchive<'a>) -> Result<(), RomFsError> {
        self.layers.try_reserve(1).map_err(|_| RomFsError::AllocationFailure)?;
        self.layers.push(layer);
        Ok(())
    }

    fn winning_entry(&self, path: &str) -> Result<Option<(usize, RomFsEntryType)>, RomFsError> {
        let components = RomFsArchive::path_components(path)?;
        if components.is_empty() {
            return if self.layers.is_empty() {
                Ok(None)
            } else {
                Ok(Some((self.layers.len() - 1, RomFsEntryType::Directory)))
            };
        }

        let mut prefix = String::new();
        for (index, component) in components.iter().enumerate() {
            if !prefix.is_empty() {
                prefix.try_reserve(1).map_err(|_| RomFsError::AllocationFailure)?;
                prefix.push('/');
            }
            prefix.try_reserve(component.len()).map_err(|_| RomFsError::AllocationFailure)?;
            prefix.push_str(component);

            let mut winner = None;
            for layer_index in (0..self.layers.len()).rev() {
                match self.layers[layer_index].entry_type(&prefix) {
                    Ok(entry_type) => {
                        winner = Some((layer_index, entry_type));
                        break;
                    }
                    Err(RomFsError::FileNotFound | RomFsError::DirectoryNotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            let Some((layer_index, entry_type)) = winner else {
                return Ok(None);
            };
            let is_last = index + 1 == components.len();
            if !is_last && entry_type == RomFsEntryType::File {
                // A higher-priority file replaces a lower-priority directory
                // and must hide all descendants from older layers.
                return Err(RomFsError::DirectoryNotFound);
            }
            if is_last {
                return Ok(Some((layer_index, entry_type)));
            }
        }
        Ok(None)
    }

    pub fn entry_type(&self, path: &str) -> Result<RomFsEntryType, RomFsError> {
        self.winning_entry(path)?.map(|(_, kind)| kind).ok_or(RomFsError::FileNotFound)
    }

    pub fn open_file(&self, path: &str) -> Result<RomFsFileSource<'a>, RomFsError> {
        let Some((layer_index, entry_type)) = self.winning_entry(path)? else {
            return Err(RomFsError::FileNotFound);
        };
        if entry_type != RomFsEntryType::File {
            return Err(RomFsError::ExpectedFile);
        }
        self.layers[layer_index].open_file(path)
    }

    /// Merge directory children from low to high priority. A later layer
    /// replaces an earlier entry with the same name, including file/directory
    /// type changes. Ancestor file replacements hide lower directory trees.
    pub fn read_directory(&self, path: &str) -> Result<Vec<RomFsDirectoryEntry>, RomFsError> {
        let Some((_, entry_type)) = self.winning_entry(path)? else {
            return Err(RomFsError::DirectoryNotFound);
        };
        if entry_type != RomFsEntryType::Directory {
            return Err(RomFsError::ExpectedDirectory);
        }

        let mut merged: Vec<RomFsDirectoryEntry> = Vec::new();
        for layer in self.layers.iter() {
            match layer.entry_type(path) {
                Ok(RomFsEntryType::Directory) => {
                    for child in layer.read_directory_path(path)? {
                        if let Some(existing) = merged.iter_mut().find(|entry| entry.name == child.name) {
                            *existing = child;
                        } else {
                            merged.try_reserve(1).map_err(|_| RomFsError::AllocationFailure)?;
                            merged.push(child);
                        }
                    }
                }
                Ok(RomFsEntryType::File) => {}
                Err(RomFsError::FileNotFound | RomFsError::DirectoryNotFound) => {}
                Err(error) => return Err(error),
            }
        }
        merged.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        Ok(merged)
    }

    /// Path-named alias consistent with RomFsArchive's directory API.
    pub fn read_directory_path(&self, path: &str) -> Result<Vec<RomFsDirectoryEntry>, RomFsError> {
        self.read_directory(path)
    }

    pub fn read_file(&self, path: &str, maximum_bytes: u64) -> Result<Vec<u8>, RomFsError> {
        let source = self.open_file(path)?;
        if source.len() > maximum_bytes || source.len() > usize::MAX as u64 {
            return Err(RomFsError::FileTooLarge);
        }
        let mut output = Vec::new();
        output.try_reserve_exact(source.len() as usize).map_err(|_| RomFsError::AllocationFailure)?;
        output.resize(source.len() as usize, 0);
        if !output.is_empty() {
            source.read_at(0, &mut output).map_err(RomFsError::SourceRead)?;
        }
        Ok(output)
    }
}
impl Default for RomFsOverlay<'_> {
    fn default() -> Self { Self::new() }
}

pub fn romfs_path_from_host_path(path: &Path) -> Result<String, RomFsError> {
    let mut components = Vec::new();
    for component in path.components() {
        let value = component.as_os_str().to_str().ok_or(RomFsError::InvalidPath)?;
        if value.is_empty() || value == "/" { continue; }
        if value == "." || value == ".." || value.contains('\\') { return Err(RomFsError::InvalidPath); }
        components.push(value);
    }
    Ok(components.join("/"))
}

/// Stable parser contract check used by the core self-check.
pub fn abi_self_check() -> bool {
    ROMFS_HEADER_SIZE == 0x50
        && ROMFS_DIRECTORY_RECORD_SIZE == 0x18
        && ROMFS_FILE_RECORD_SIZE == 0x20
        && ROMFS_NO_ENTRY == u32::MAX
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

    fn make_romfs_files(files: &[(&str, &[u8])]) -> Vec<u8> {
        assert!(!files.is_empty());
        let dir_meta_offset = ROMFS_HEADER_SIZE as usize;
        let dir_meta_size = 28usize;
        let dir_hash_offset = dir_meta_offset + dir_meta_size;
        let file_meta_offset = dir_hash_offset + 4;
        let mut record_offsets = Vec::new();
        record_offsets.try_reserve_exact(files.len()).unwrap();
        let mut file_meta_size = 0usize;
        for (name, _) in files {
            file_meta_size = (file_meta_size + 3) & !3;
            record_offsets.push(file_meta_size);
            file_meta_size += 0x20 + name.len();
        }
        file_meta_size = (file_meta_size + 3) & !3;
        let file_hash_offset = file_meta_offset + file_meta_size;
        let data_offset = file_hash_offset + 4;
        let payload_size: usize = files.iter().map(|(_, payload)| payload.len()).sum();
        let mut bytes = vec![0u8; data_offset + payload_size];

        put64(&mut bytes, 0, ROMFS_HEADER_SIZE);
        put64(&mut bytes, 8, dir_hash_offset as u64);
        put64(&mut bytes, 0x10, 4);
        put64(&mut bytes, 0x18, dir_meta_offset as u64);
        put64(&mut bytes, 0x20, dir_meta_size as u64);
        put64(&mut bytes, 0x28, file_hash_offset as u64);
        put64(&mut bytes, 0x30, 4);
        put64(&mut bytes, 0x38, file_meta_offset as u64);
        put64(&mut bytes, 0x40, file_meta_size as u64);
        put64(&mut bytes, 0x48, data_offset as u64);

        put32(&mut bytes, dir_meta_offset, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 4, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 8, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 12, record_offsets[0] as u32);
        put32(&mut bytes, dir_meta_offset + 16, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 20, 0);

        let mut payload_offset = 0usize;
        for (index, (name, payload)) in files.iter().enumerate() {
            let record = file_meta_offset + record_offsets[index];
            put32(&mut bytes, record, 0);
            put32(&mut bytes, record + 4, record_offsets.get(index + 1)
                .map(|offset| *offset as u32).unwrap_or(ROMFS_NO_ENTRY));
            put64(&mut bytes, record + 8, payload_offset as u64);
            put64(&mut bytes, record + 16, payload.len() as u64);
            put32(&mut bytes, record + 24, ROMFS_NO_ENTRY);
            put32(&mut bytes, record + 28, name.len() as u32);
            bytes[record + 0x20..record + 0x20 + name.len()]
                .copy_from_slice(name.as_bytes());
            bytes[data_offset + payload_offset..data_offset + payload_offset + payload.len()]
                .copy_from_slice(payload);
            payload_offset += payload.len();
        }
        bytes
    }

    fn make_romfs(file_name: &str, payload: &[u8]) -> Vec<u8> {
        let dir_meta_offset = ROMFS_HEADER_SIZE as usize;
        let dir_hash_offset = dir_meta_offset + 28;
        let file_meta_offset = dir_hash_offset + 4;
        let file_hash_offset = file_meta_offset + 0x20 + file_name.len();
        let data_offset = file_hash_offset + 4;
        let mut bytes = vec![0u8; data_offset + payload.len()];

        put64(&mut bytes, 0, ROMFS_HEADER_SIZE);
        put64(&mut bytes, 8, dir_hash_offset as u64);
        put64(&mut bytes, 0x10, 4);
        put64(&mut bytes, 0x18, dir_meta_offset as u64);
        put64(&mut bytes, 0x20, 28);
        put64(&mut bytes, 0x28, file_hash_offset as u64);
        put64(&mut bytes, 0x30, 4);
        put64(&mut bytes, 0x38, file_meta_offset as u64);
        put64(&mut bytes, 0x40, (0x20 + file_name.len()) as u64);
        put64(&mut bytes, 0x48, data_offset as u64);

        // Root directory entry at relative metadata offset zero.
        put32(&mut bytes, dir_meta_offset, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 4, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 8, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 12, 0);
        put32(&mut bytes, dir_meta_offset + 16, ROMFS_NO_ENTRY);
        put32(&mut bytes, dir_meta_offset + 20, 0);

        // Root's first file is at metadata offset zero.
        put32(&mut bytes, file_meta_offset, 0);
        put32(&mut bytes, file_meta_offset + 4, ROMFS_NO_ENTRY);
        put64(&mut bytes, file_meta_offset + 8, 0);
        put64(&mut bytes, file_meta_offset + 16, payload.len() as u64);
        put32(&mut bytes, file_meta_offset + 24, ROMFS_NO_ENTRY);
        put32(&mut bytes, file_meta_offset + 28, file_name.len() as u32);
        bytes[file_meta_offset + 0x20..file_meta_offset + 0x20 + file_name.len()]
            .copy_from_slice(file_name.as_bytes());
        bytes[data_offset..].copy_from_slice(payload);
        bytes
    }

    #[test]
    fn parses_and_reads_root_file_from_romfs() {
        let bytes = make_romfs("control.nacp", b"nacp-data");
        let source = SliceSource::new(&bytes);
        let archive = RomFsArchive::parse(&source).unwrap();
        assert_eq!(archive.read_file("control.nacp", 100).unwrap(), b"nacp-data");
    }

    #[test]
    fn rejects_traversal_and_invalid_file_ranges() {
        let bytes = make_romfs("control.nacp", b"nacp-data");
        let source = SliceSource::new(&bytes);
        let archive = RomFsArchive::parse(&source).unwrap();
        assert_eq!(RomFsArchive::path_components("../control.nacp"), Err(RomFsError::InvalidPath));
        assert_eq!(archive.read_file("control.nacp", 2), Err(RomFsError::FileTooLarge));
    }

    #[test]
    fn directory_enumeration_reports_root_files_and_sizes() {
        let bytes = make_romfs("control.nacp", b"nacp-data");
        let source = SliceSource::new(&bytes);
        let archive = RomFsArchive::parse(&source).unwrap();
        assert_eq!(archive.entry_type("/"), Ok(RomFsEntryType::Directory));
        assert_eq!(archive.entry_type("control.nacp"), Ok(RomFsEntryType::File));
        assert_eq!(
            archive.read_directory_path("/").unwrap(),
            vec![RomFsDirectoryEntry {
                name: "control.nacp".to_owned(),
                entry_type: RomFsEntryType::File,
                file_size: 9,
            }],
        );
        assert_eq!(archive.read_directory_path("control.nacp"), Err(RomFsError::ExpectedDirectory));
    }

    #[test]
    fn overlay_directory_union_and_update_replacement_are_consistent() {
        let base_bytes = make_romfs_files(&[
            ("shared.nacp", b"base"),
            ("base-only.nacp", b"base"),
        ]);
        let update_bytes = make_romfs_files(&[
            ("shared.nacp", b"update"),
            ("update-only.nacp", b"new"),
        ]);
        let base_source = SliceSource::new(&base_bytes);
        let update_source = SliceSource::new(&update_bytes);
        let base = RomFsArchive::parse(&base_source).unwrap();
        let update = RomFsArchive::parse(&update_source).unwrap();
        let mut overlay = RomFsOverlay::new();
        overlay.push_layer(&base).unwrap();
        overlay.push_layer(&update).unwrap();

        let entries = overlay.read_directory_path("/").unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "base-only.nacp");
        assert_eq!(entries[1].name, "shared.nacp");
        assert_eq!(entries[1].entry_type, RomFsEntryType::File);
        assert_eq!(entries[1].file_size, 6);
        assert_eq!(entries[2].name, "update-only.nacp");
        assert_eq!(entries[2].file_size, 3);
        assert_eq!(overlay.read_file("shared.nacp", 32).unwrap(), b"update");
        assert_eq!(base.read_file("shared.nacp", 32).unwrap(), b"base");
    }

    #[test]
    fn overlay_prefers_newer_layer_without_mutating_base() {
        let base_bytes = make_romfs("main.npdm", b"base");
        let update_bytes = make_romfs("main.npdm", b"update");
        let base_source = SliceSource::new(&base_bytes);
        let update_source = SliceSource::new(&update_bytes);
        let base = RomFsArchive::parse(&base_source).unwrap();
        let update = RomFsArchive::parse(&update_source).unwrap();
        let mut overlay = RomFsOverlay::new();
        overlay.push_layer(&base).unwrap();
        overlay.push_layer(&update).unwrap();
        assert_eq!(overlay.read_file("main.npdm", 100).unwrap(), b"update");
        assert_eq!(base.read_file("main.npdm", 100).unwrap(), b"base");
    }

    #[test]
    fn rejects_cycles_in_directory_sibling_chains() {
        let mut bytes = make_romfs("x", b"x");
        // Create self-link in the root's child-file list.
        let file_meta_offset = u64::from_le_bytes(bytes[0x38..0x40].try_into().unwrap()) as usize;
        put32(&mut bytes, file_meta_offset + 4, 0);
        let source = SliceSource::new(&bytes);
        let archive = RomFsArchive::parse(&source).unwrap();
        assert!(matches!(archive.open_file("missing"), Err(RomFsError::DirectoryCycle)));
    }
}
