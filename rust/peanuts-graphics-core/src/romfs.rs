//! Pure-Rust bounded Nintendo Switch RomFS parser and positional reader.
//!
//! Avoids loading whole RomFS images into memory so Nothing Phone 3a (A059)
//! stays within its conservative guest-memory budget and UFS 2.2 positional
//! read policy (`<= 1 MiB` per read chunk).
//!
//! Layout follows public Switchbrew RomFS specification (no proprietary data).

use std::sync::Arc;
use crate::memory_pools::{reserve_active_memory_pool, MemoryPoolKind, MemoryPoolLease};

pub const ROMFS_HEADER_SIZE: usize = 0x50;
pub const ROMFS_ENTRY_EMPTY: u32 = u32::MAX;
pub const MAX_ROMFS_READ_BYTES: usize = 1024 * 1024;
pub const MAX_ROMFS_PATH_BYTES: usize = 0x301;
pub const MAX_ROMFS_DEPTH: usize = 64;
pub const MAX_ROMFS_TRAVERSAL_STEPS: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RomFsError {
    InvalidHeader,
    OutOfBounds,
    ArithmeticOverflow,
    InvalidPath,
    PathNotFound,
    NotAFile,
    NotADirectory,
    ReadTooLarge,
    LimitExceeded,
    SourceIo,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RomFsEntryType {
    Dir = 0,
    File = 1,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RomFsFileHandle {
    pub data_offset: u64,
    pub byte_len: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RomFsDirEntry {
    pub name: String,
    pub entry_type: RomFsEntryType,
    pub file_size: u64,
    /// Shared System-pool charge for the complete directory listing allocation.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RomFsHeader {
    pub header_size: u64,
    pub dir_hash_table_offset: u64,
    pub dir_hash_table_size: u64,
    pub dir_meta_table_offset: u64,
    pub dir_meta_table_size: u64,
    pub file_hash_table_offset: u64,
    pub file_hash_table_size: u64,
    pub file_meta_table_offset: u64,
    pub file_meta_table_size: u64,
    pub file_data_offset: u64,
}

/// Random-access backing source for a Switch RomFS image (in-memory slice for
/// tests or bounded positional reader over a verified Program NCA).
pub trait RomFsSource: Send + Sync {
    fn total_len(&self) -> u64;
    fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<(), RomFsError>;
}

impl RomFsSource for Vec<u8> {
    fn total_len(&self) -> u64 {
        self.len() as u64
    }

    fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<(), RomFsError> {
        let start = usize::try_from(offset).map_err(|_| RomFsError::OutOfBounds)?;
        let end = start
            .checked_add(out.len())
            .ok_or(RomFsError::ArithmeticOverflow)?;
        if end > self.len() {
            return Err(RomFsError::OutOfBounds);
        }
        out.copy_from_slice(&self[start..end]);
        Ok(())
    }
}

fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

fn checked_region(total: u64, off: u64, size: u64) -> Result<(), RomFsError> {
    let end = off.checked_add(size).ok_or(RomFsError::ArithmeticOverflow)?;
    if end > total {
        return Err(RomFsError::OutOfBounds);
    }
    Ok(())
}

/// Validated RomFS view over any positional `RomFsSource`.
#[derive(Clone)]
pub struct RomFsReader {
    source: Arc<dyn RomFsSource>,
    header: RomFsHeader,
}

impl RomFsReader {
    pub fn open(source: Arc<dyn RomFsSource>) -> Result<Self, RomFsError> {
        let total = source.total_len();
        if total < ROMFS_HEADER_SIZE as u64 {
            return Err(RomFsError::InvalidHeader);
        }
        let mut raw = [0u8; ROMFS_HEADER_SIZE];
        source.read_at(0, &mut raw)?;
        let header = RomFsHeader {
            header_size: read_u64_le(&raw, 0x00),
            dir_hash_table_offset: read_u64_le(&raw, 0x08),
            dir_hash_table_size: read_u64_le(&raw, 0x10),
            dir_meta_table_offset: read_u64_le(&raw, 0x18),
            dir_meta_table_size: read_u64_le(&raw, 0x20),
            file_hash_table_offset: read_u64_le(&raw, 0x28),
            file_hash_table_size: read_u64_le(&raw, 0x30),
            file_meta_table_offset: read_u64_le(&raw, 0x38),
            file_meta_table_size: read_u64_le(&raw, 0x40),
            file_data_offset: read_u64_le(&raw, 0x48),
        };
        if header.header_size != ROMFS_HEADER_SIZE as u64 {
            return Err(RomFsError::InvalidHeader);
        }
        checked_region(total, header.dir_hash_table_offset, header.dir_hash_table_size)?;
        checked_region(total, header.dir_meta_table_offset, header.dir_meta_table_size)?;
        checked_region(total, header.file_hash_table_offset, header.file_hash_table_size)?;
        checked_region(total, header.file_meta_table_offset, header.file_meta_table_size)?;
        if header.file_data_offset > total {
            return Err(RomFsError::InvalidHeader);
        }
        // Root directory metadata entry is 0x18 bytes minimum at offset 0.
        if header.dir_meta_table_size < 0x18 {
            return Err(RomFsError::InvalidHeader);
        }
        Ok(Self { source, header })
    }

    pub fn total_len(&self) -> u64 {
        self.source.total_len()
    }

    pub const fn header(&self) -> &RomFsHeader {
        &self.header
    }

    /// Reads raw bytes directly from the underlying RomFS image (backing `IStorage::Read`).
    pub fn read_storage_at(&self, offset: u64, out: &mut [u8]) -> Result<(), RomFsError> {
        if out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RomFsError::ReadTooLarge);
        }
        checked_region(self.source.total_len(), offset, out.len() as u64)?;
        self.source.read_at(offset, out)
    }

    fn read_dir_meta(&self, meta_off: u32) -> Result<(u32, u32, u32, u32, String), RomFsError> {
        if u64::from(meta_off).checked_add(0x18).is_none_or(|e| e > self.header.dir_meta_table_size) {
            return Err(RomFsError::OutOfBounds);
        }
        let abs = self
            .header
            .dir_meta_table_offset
            .checked_add(u64::from(meta_off))
            .ok_or(RomFsError::ArithmeticOverflow)?;
        let mut hdr = [0u8; 0x18];
        self.source.read_at(abs, &mut hdr)?;
        let sibling = read_u32_le(&hdr, 0x04);
        let child_dir = read_u32_le(&hdr, 0x08);
        let child_file = read_u32_le(&hdr, 0x0c);
        let name_len = read_u32_le(&hdr, 0x14) as usize;
        if name_len > MAX_ROMFS_PATH_BYTES {
            return Err(RomFsError::InvalidPath);
        }
        if u64::from(meta_off) + 0x18 + name_len as u64 > self.header.dir_meta_table_size {
            return Err(RomFsError::OutOfBounds);
        }
        let mut name_buf = vec![0u8; name_len];
        if name_len > 0 {
            self.source.read_at(abs + 0x18, &mut name_buf)?;
        }
        let name = String::from_utf8(name_buf).map_err(|_| RomFsError::InvalidPath)?;
        Ok((sibling, child_dir, child_file, name_len as u32, name))
    }

    fn read_file_meta(&self, meta_off: u32) -> Result<(u32, u64, u64, String), RomFsError> {
        if u64::from(meta_off).checked_add(0x20).is_none_or(|e| e > self.header.file_meta_table_size) {
            return Err(RomFsError::OutOfBounds);
        }
        let abs = self
            .header
            .file_meta_table_offset
            .checked_add(u64::from(meta_off))
            .ok_or(RomFsError::ArithmeticOverflow)?;
        let mut hdr = [0u8; 0x20];
        self.source.read_at(abs, &mut hdr)?;
        let sibling = read_u32_le(&hdr, 0x04);
        let data_off = read_u64_le(&hdr, 0x08);
        let data_size = read_u64_le(&hdr, 0x10);
        let name_len = read_u32_le(&hdr, 0x1c) as usize;
        if name_len > MAX_ROMFS_PATH_BYTES {
            return Err(RomFsError::InvalidPath);
        }
        if u64::from(meta_off) + 0x20 + name_len as u64 > self.header.file_meta_table_size {
            return Err(RomFsError::OutOfBounds);
        }
        let abs_data = self
            .header
            .file_data_offset
            .checked_add(data_off)
            .ok_or(RomFsError::ArithmeticOverflow)?;
        checked_region(self.source.total_len(), abs_data, data_size)?;
        let mut name_buf = vec![0u8; name_len];
        if name_len > 0 {
            self.source.read_at(abs + 0x20, &mut name_buf)?;
        }
        let name = String::from_utf8(name_buf).map_err(|_| RomFsError::InvalidPath)?;
        Ok((sibling, abs_data, data_size, name))
    }

    fn split_path(path: &str) -> Result<Vec<&str>, RomFsError> {
        if path.len() > MAX_ROMFS_PATH_BYTES || path.contains('\0') {
            return Err(RomFsError::InvalidPath);
        }
        let trimmed = path.strip_prefix('/').unwrap_or(path);
        let mut parts = Vec::new();
        for seg in trimmed.split('/') {
            if seg.is_empty() || seg == "." {
                continue;
            }
            if seg == ".." {
                return Err(RomFsError::InvalidPath);
            }
            parts.push(seg);
            if parts.len() > MAX_ROMFS_DEPTH {
                return Err(RomFsError::LimitExceeded);
            }
        }
        Ok(parts)
    }

    fn find_child_dir(&self, dir_meta_off: u32, target: &str) -> Result<Option<u32>, RomFsError> {
        let (_, mut cur, _, _, _) = self.read_dir_meta(dir_meta_off)?;
        let mut steps = 0usize;
        while cur != ROMFS_ENTRY_EMPTY {
            steps += 1;
            if steps > MAX_ROMFS_TRAVERSAL_STEPS {
                return Err(RomFsError::LimitExceeded);
            }
            let (sibling, _, _, _, name) = self.read_dir_meta(cur)?;
            if name == target {
                return Ok(Some(cur));
            }
            cur = sibling;
        }
        Ok(None)
    }

    fn find_child_file(
        &self,
        dir_meta_off: u32,
        target: &str,
    ) -> Result<Option<RomFsFileHandle>, RomFsError> {
        let (_, _, mut cur, _, _) = self.read_dir_meta(dir_meta_off)?;
        let mut steps = 0usize;
        while cur != ROMFS_ENTRY_EMPTY {
            steps += 1;
            if steps > MAX_ROMFS_TRAVERSAL_STEPS {
                return Err(RomFsError::LimitExceeded);
            }
            let (sibling, abs_data, data_size, name) = self.read_file_meta(cur)?;
            if name == target {
                return Ok(Some(RomFsFileHandle {
                    data_offset: abs_data,
                    byte_len: data_size,
                }));
            }
            cur = sibling;
        }
        Ok(None)
    }

    fn reserve_path_metadata_scratch() -> Result<Option<MemoryPoolLease>, RomFsError> {
        let bytes = (2 * MAX_ROMFS_PATH_BYTES)
            .checked_add(MAX_ROMFS_DEPTH * core::mem::size_of::<&str>())
            .and_then(|value| u64::try_from(value).ok())
            .ok_or(RomFsError::LimitExceeded)?;
        reserve_active_memory_pool(MemoryPoolKind::System, bytes)
            .map_err(|_| RomFsError::SourceIo)
    }

    pub fn entry_type(&self, path: &str) -> Result<RomFsEntryType, RomFsError> {
        let _path_scratch_lease = Self::reserve_path_metadata_scratch()?;
        let parts = Self::split_path(path)?;
        if parts.is_empty() {
            return Ok(RomFsEntryType::Dir);
        }
        let mut dir_off = 0u32;
        for &seg in &parts[..parts.len() - 1] {
            dir_off = self
                .find_child_dir(dir_off, seg)?
                .ok_or(RomFsError::PathNotFound)?;
        }
        let leaf = parts[parts.len() - 1];
        if self.find_child_file(dir_off, leaf)?.is_some() {
            return Ok(RomFsEntryType::File);
        }
        if self.find_child_dir(dir_off, leaf)?.is_some() {
            return Ok(RomFsEntryType::Dir);
        }
        Err(RomFsError::PathNotFound)
    }

    pub fn open_file(&self, path: &str) -> Result<RomFsFileHandle, RomFsError> {
        let _path_scratch_lease = Self::reserve_path_metadata_scratch()?;
        let parts = Self::split_path(path)?;
        let Some((&leaf, parents)) = parts.split_last() else {
            return Err(RomFsError::NotAFile);
        };
        let mut dir_off = 0u32;
        for &seg in parents {
            dir_off = self
                .find_child_dir(dir_off, seg)?
                .ok_or(RomFsError::PathNotFound)?;
        }
        self.find_child_file(dir_off, leaf)?
            .ok_or(RomFsError::PathNotFound)
    }

    pub fn read_file_at(
        &self,
        handle: RomFsFileHandle,
        rel_offset: u64,
        out: &mut [u8],
    ) -> Result<usize, RomFsError> {
        if out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RomFsError::ReadTooLarge);
        }
        if rel_offset >= handle.byte_len || out.is_empty() {
            return Ok(0);
        }
        let avail = handle.byte_len - rel_offset;
        let to_read = (out.len() as u64).min(avail) as usize;
        let abs = handle
            .data_offset
            .checked_add(rel_offset)
            .ok_or(RomFsError::ArithmeticOverflow)?;
        self.source.read_at(abs, &mut out[..to_read])?;
        Ok(to_read)
    }

    pub fn list_directory(&self, path: &str) -> Result<Vec<RomFsDirEntry>, RomFsError> {
        // At most 4,096 children are traversed and each on-disk name is at
        // most MAX_ROMFS_PATH_BYTES. Reserve before constructing path parts,
        // names and the result vector, then shrink to the retained footprint.
        let maximum_bytes = MAX_ROMFS_TRAVERSAL_STEPS
            .checked_mul(core::mem::size_of::<RomFsDirEntry>() + MAX_ROMFS_PATH_BYTES)
            .and_then(|bytes| bytes.checked_add(MAX_ROMFS_DEPTH * core::mem::size_of::<&str>()))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(RomFsError::LimitExceeded)?;
        let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, maximum_bytes)
            .map_err(|_| RomFsError::SourceIo)?;
        let parts = Self::split_path(path)?;
        let mut dir_off = 0u32;
        for &seg in &parts {
            dir_off = self
                .find_child_dir(dir_off, seg)?
                .ok_or(RomFsError::PathNotFound)?;
        }
        let (_, mut child_dir, mut child_file, _, _) = self.read_dir_meta(dir_off)?;
        let mut entries = Vec::new();
        entries.try_reserve_exact(MAX_ROMFS_TRAVERSAL_STEPS)
            .map_err(|_| RomFsError::SourceIo)?;
        let mut steps = 0usize;
        while child_dir != ROMFS_ENTRY_EMPTY {
            steps += 1;
            if steps > MAX_ROMFS_TRAVERSAL_STEPS {
                return Err(RomFsError::LimitExceeded);
            }
            let (sibling, _, _, _, name) = self.read_dir_meta(child_dir)?;
            entries.push(RomFsDirEntry {
                name,
                entry_type: RomFsEntryType::Dir,
                file_size: 0,
                _pool_lease: None,
            });
            child_dir = sibling;
        }
        while child_file != ROMFS_ENTRY_EMPTY {
            steps += 1;
            if steps > MAX_ROMFS_TRAVERSAL_STEPS {
                return Err(RomFsError::LimitExceeded);
            }
            let (sibling, _, data_size, name) = self.read_file_meta(child_file)?;
            entries.push(RomFsDirEntry {
                name,
                entry_type: RomFsEntryType::File,
                file_size: data_size,
                _pool_lease: None,
            });
            child_file = sibling;
        }
        let retained_bytes = entries.capacity()
            .checked_mul(core::mem::size_of::<RomFsDirEntry>())
            .and_then(|bytes| entries.iter().try_fold(bytes, |total, entry| {
                total.checked_add(entry.name.capacity())
            }))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(RomFsError::LimitExceeded)?;
        if retained_bytes == 0 {
            pool_lease.take();
        } else if let Some(lease) = pool_lease.as_mut() {
            lease.resize(retained_bytes).map_err(|_| RomFsError::SourceIo)?;
        }
        let shared_lease = pool_lease.map(Arc::new);
        for entry in &mut entries {
            entry._pool_lease = shared_lease.clone();
        }
        Ok(entries)
    }
}

/// Minimal Switch RomFS builder for deterministic unit/integration tests.
#[cfg(test)]
pub(crate) fn build_test_romfs(files: &[(&str, &[u8])]) -> Vec<u8> {
    fn align4(v: usize) -> usize {
        (v + 3) & !3
    }
    let dir_hash = [ROMFS_ENTRY_EMPTY; 4];
    let file_hash = [ROMFS_ENTRY_EMPTY; 4];

    // Single root directory referencing a flat list of files under "/".
    let mut file_meta = Vec::new();
    let mut file_data = Vec::new();
    let mut offsets: Vec<usize> = Vec::with_capacity(files.len());
    for (name, data) in files {
        let cur_off = file_meta.len();
        offsets.push(cur_off);
        let name_b = name.as_bytes();
        let entry_len = align4(0x20 + name_b.len());
        file_meta.resize(cur_off + entry_len, 0);
        // parent = 0 (root)
        file_meta[cur_off..cur_off + 4].copy_from_slice(&0u32.to_le_bytes());
        // sibling patched after
        file_meta[cur_off + 4..cur_off + 8].copy_from_slice(&ROMFS_ENTRY_EMPTY.to_le_bytes());
        // data_offset
        let d_off = file_data.len() as u64;
        file_meta[cur_off + 8..cur_off + 16].copy_from_slice(&d_off.to_le_bytes());
        // data_size
        file_meta[cur_off + 16..cur_off + 24].copy_from_slice(&(data.len() as u64).to_le_bytes());
        // hash bucket next = empty
        file_meta[cur_off + 24..cur_off + 28].copy_from_slice(&ROMFS_ENTRY_EMPTY.to_le_bytes());
        // name_len
        file_meta[cur_off + 28..cur_off + 32].copy_from_slice(&(name_b.len() as u32).to_le_bytes());
        file_meta[cur_off + 32..cur_off + 32 + name_b.len()].copy_from_slice(name_b);
        file_data.extend_from_slice(data);
    }
    for i in 0..offsets.len().saturating_sub(1) {
        let off = offsets[i];
        let next = offsets[i + 1] as u32;
        file_meta[off + 4..off + 8].copy_from_slice(&next.to_le_bytes());
    }

    let mut dir_meta = vec![0u8; 0x18];
    dir_meta[0x00..0x04].copy_from_slice(&0u32.to_le_bytes()); // parent
    dir_meta[0x04..0x08].copy_from_slice(&ROMFS_ENTRY_EMPTY.to_le_bytes()); // sibling
    dir_meta[0x08..0x0c].copy_from_slice(&ROMFS_ENTRY_EMPTY.to_le_bytes()); // child dir
    let first_file = offsets.first().copied().map_or(ROMFS_ENTRY_EMPTY, |v| v as u32);
    dir_meta[0x0c..0x10].copy_from_slice(&first_file.to_le_bytes()); // child file
    dir_meta[0x10..0x14].copy_from_slice(&ROMFS_ENTRY_EMPTY.to_le_bytes()); // hash next
    dir_meta[0x14..0x18].copy_from_slice(&0u32.to_le_bytes()); // name len

    let dir_hash_off = ROMFS_HEADER_SIZE as u64;
    let dir_hash_sz = (dir_hash.len() * 4) as u64;
    let dir_meta_off = dir_hash_off + dir_hash_sz;
    let dir_meta_sz = dir_meta.len() as u64;
    let file_hash_off = dir_meta_off + dir_meta_sz;
    let file_hash_sz = (file_hash.len() * 4) as u64;
    let file_meta_off = file_hash_off + file_hash_sz;
    let file_meta_sz = file_meta.len() as u64;
    let data_off = file_meta_off + file_meta_sz;

    let mut out = Vec::new();
    out.extend_from_slice(&(ROMFS_HEADER_SIZE as u64).to_le_bytes());
    out.extend_from_slice(&dir_hash_off.to_le_bytes());
    out.extend_from_slice(&dir_hash_sz.to_le_bytes());
    out.extend_from_slice(&dir_meta_off.to_le_bytes());
    out.extend_from_slice(&dir_meta_sz.to_le_bytes());
    out.extend_from_slice(&file_hash_off.to_le_bytes());
    out.extend_from_slice(&file_hash_sz.to_le_bytes());
    out.extend_from_slice(&file_meta_off.to_le_bytes());
    out.extend_from_slice(&file_meta_sz.to_le_bytes());
    out.extend_from_slice(&data_off.to_le_bytes());
    for v in dir_hash {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&dir_meta);
    for v in file_hash {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&file_meta);
    out.extend_from_slice(&file_data);
    out
}

pub const fn abi_self_check() -> bool {
    ROMFS_HEADER_SIZE == 0x50 && MAX_ROMFS_READ_BYTES == 1024 * 1024
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_switch_romfs_and_reads_bounded_file_slices() {
        let raw = build_test_romfs(&[
            ("hello.txt", b"Peanuts Atmosphere RomFS"),
            ("shader.bin", &[0x11, 0x22, 0x33, 0x44]),
        ]);
        let reader = RomFsReader::open(Arc::new(raw)).unwrap();
        assert_eq!(reader.entry_type("/").unwrap(), RomFsEntryType::Dir);
        assert_eq!(reader.entry_type("/hello.txt").unwrap(), RomFsEntryType::File);
        assert_eq!(reader.entry_type("/missing").unwrap_err(), RomFsError::PathNotFound);
        assert_eq!(reader.entry_type("/../escape").unwrap_err(), RomFsError::InvalidPath);

        let entries = reader.list_directory("/").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "hello.txt");
        assert_eq!(entries[1].file_size, 4);

        let fh = reader.open_file("/hello.txt").unwrap();
        let mut buf = [0u8; 10];
        assert_eq!(reader.read_file_at(fh, 8, &mut buf).unwrap(), 10);
        assert_eq!(&buf, b"Atmosphere");

        let mut tail = [0u8; 16];
        assert_eq!(reader.read_file_at(fh, 20, &mut tail).unwrap(), 4);
        assert_eq!(&tail[..4], b"omFS");
    }

    #[test]
    fn rejects_truncated_header() {
        let bad = vec![0u8; 32];
        assert!(matches!(
            RomFsReader::open(Arc::new(bad)),
            Err(RomFsError::InvalidHeader)
        ));
    }
}
