//! Read-only Horizon FSP-SRV filesystem contract and bounded helpers.
//!
//! This module defines the backend contract used by the guest IPC service.
//! Production mounts are created only from authenticated title RomFS sources;
//! the in-memory backend exists solely for deterministic service tests.

use std::collections::BTreeMap;
use std::sync::Arc;

pub const MAX_FSP_PATH_BYTES: usize = 0x300;
pub const MAX_FSP_READ_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FSP_OPEN_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const HORIZON_DIRECTORY_ENTRY_SIZE: usize = 0x310;
pub const HORIZON_DIRECTORY_ENTRY_NAME_SIZE: usize = 0x301;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FspEntryType {
    File,
    Directory,
}

impl FspEntryType {
    /// Horizon fs::DirectoryEntryType wire value.
    pub const fn directory_entry_wire_value(self) -> u8 {
        match self {
            Self::Directory => 0,
            Self::File => 1,
        }
    }

    /// Horizon fs::EntryType wire value returned by GetEntryType.
    pub const fn entry_type_wire_value(self) -> u32 {
        match self {
            Self::File => 0,
            Self::Directory => 1,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FspDirectoryEntry {
    pub name: String,
    pub entry_type: FspEntryType,
    pub file_size: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FspError {
    InvalidPath,
    NotFound,
    NotFile,
    NotDirectory,
    ReadOnly,
    FileTooLarge,
    InvalidOffset,
    SourceChanged,
    AllocationFailure,
    BackendFailure,
}

/// A retained, read-only file object. Implementations can pin a validated
/// backing so FSP reads do not reopen or reauthenticate it.
pub trait FspReadOnlyFile: Send + Sync {
    fn file_size(&self) -> u64;
    fn read_file_range(&self, offset: u64, maximum_bytes: u64) -> Result<Vec<u8>, FspError>;
}

/// Immutable filesystem view exposed through FSP-SRV. Open files retain path
/// metadata and read only the requested ranges from authenticated storage.
pub trait FspReadOnlyBackend: Send + Sync {
    fn open_file_handle(
        &self,
        _path: &str,
    ) -> Result<Option<Arc<dyn FspReadOnlyFile>>, FspError> {
        Ok(None)
    }
    fn entry_type(&self, path: &str) -> Result<FspEntryType, FspError>;
    fn read_file(&self, path: &str, maximum_bytes: u64) -> Result<Arc<[u8]>, FspError>;
    fn read_directory(&self, path: &str) -> Result<Vec<FspDirectoryEntry>, FspError>;

    fn file_size(&self, path: &str) -> Result<u64, FspError> {
        self.read_file(path, u64::MAX).map(|bytes| bytes.len() as u64)
    }

    fn read_file_range(
        &self,
        path: &str,
        offset: u64,
        maximum_bytes: u64,
    ) -> Result<Vec<u8>, FspError> {
        let file = self.read_file(path, u64::MAX)?;
        let size = file.len() as u64;
        if offset > size { return Err(FspError::InvalidOffset); }
        let count = usize::try_from(maximum_bytes.min(size - offset))
            .map_err(|_| FspError::FileTooLarge)?;
        let start = usize::try_from(offset).map_err(|_| FspError::InvalidOffset)?;
        let end = start.checked_add(count).ok_or(FspError::InvalidOffset)?;
        let mut output = Vec::new();
        output.try_reserve_exact(count).map_err(|_| FspError::AllocationFailure)?;
        output.extend_from_slice(&file[start..end]);
        Ok(output)
    }
}

/// Validate and canonicalize a guest RomFS path. Leading/trailing separators
/// are tolerated, but absolute paths, empty interior components, dot segments,
/// backslashes, NULs and control characters are rejected.
pub fn normalize_fsp_path(path: &str) -> Result<String, FspError> {
    if path.len() > MAX_FSP_PATH_BYTES || path.contains('\0') || path.starts_with("//") {
        return Err(FspError::InvalidPath);
    }
    // FSP paths are rooted in the mounted filesystem. Accept one leading
    // separator (including the root-only path) and one trailing separator,
    // but reject repeated interior separators as malformed components.
    let relative = path.strip_prefix('/').unwrap_or(path);
    let trimmed = relative.strip_suffix('/').unwrap_or(relative);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let count = trimmed.split('/').count();
    let mut output = String::new();
    output.try_reserve_exact(trimmed.len()).map_err(|_| FspError::AllocationFailure)?;
    let mut seen = 0usize;
    for component in trimmed.split('/') {
        if component.is_empty() || component == "." || component == ".."
            || component.contains('\\')
            || component.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
        {
            return Err(FspError::InvalidPath);
        }
        if seen != 0 {
            output.push('/');
        }
        output.push_str(component);
        seen += 1;
    }
    if seen != count {
        return Err(FspError::InvalidPath);
    }
    Ok(output)
}

/// Decode a bounded NUL-terminated Path buffer supplied by a guest CMIF
/// PointerData descriptor. Trailing padding must be zero-filled.
pub fn decode_fsp_path_buffer(bytes: &[u8]) -> Result<String, FspError> {
    if bytes.is_empty() || bytes.len() > HORIZON_DIRECTORY_ENTRY_NAME_SIZE {
        return Err(FspError::InvalidPath);
    }
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    if bytes[end..].iter().any(|byte| *byte != 0) {
        return Err(FspError::InvalidPath);
    }
    let path = core::str::from_utf8(&bytes[..end]).map_err(|_| FspError::InvalidPath)?;
    normalize_fsp_path(path)
}

/// Encode one Horizon fs::DirectoryEntry (0x310 bytes).
pub fn encode_directory_entry(entry: &FspDirectoryEntry, output: &mut [u8]) -> Result<(), FspError> {
    if output.len() != HORIZON_DIRECTORY_ENTRY_SIZE {
        return Err(FspError::BackendFailure);
    }
    if entry.name.is_empty() || entry.name.len() >= HORIZON_DIRECTORY_ENTRY_NAME_SIZE
        || entry.name.contains('/') || entry.name.contains('\\')
        || entry.name.contains('\0') || entry.name.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err(FspError::InvalidPath);
    }
    output.fill(0);
    output[..entry.name.len()].copy_from_slice(entry.name.as_bytes());
    output[0x304] = entry.entry_type.directory_entry_wire_value() as i8 as u8;
    output[0x308..0x310].copy_from_slice(&entry.file_size.to_le_bytes());
    Ok(())
}

/// Deterministic read-only backend used by service-unit tests and host fixtures.
#[derive(Clone, Debug, Default)]
pub struct FspMemoryBackend {
    files: BTreeMap<String, Arc<[u8]>>,
}

impl FspMemoryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_file(&mut self, path: &str, bytes: impl Into<Arc<[u8]>>) -> Result<(), FspError> {
        let path = normalize_fsp_path(path)?;
        if path.is_empty() {
            return Err(FspError::InvalidPath);
        }
        self.files.insert(path, bytes.into());
        Ok(())
    }
}

impl FspReadOnlyBackend for FspMemoryBackend {
    fn entry_type(&self, path: &str) -> Result<FspEntryType, FspError> {
        let path = normalize_fsp_path(path)?;
        if path.is_empty() || self.files.keys().any(|file| file.starts_with(&(path.clone() + "/"))) {
            return Ok(FspEntryType::Directory);
        }
        if self.files.contains_key(&path) {
            return Ok(FspEntryType::File);
        }
        Err(FspError::NotFound)
    }

    fn read_file(&self, path: &str, maximum_bytes: u64) -> Result<Arc<[u8]>, FspError> {
        let path = normalize_fsp_path(path)?;
        let bytes = self.files.get(&path).cloned().ok_or(FspError::NotFound)?;
        if bytes.len() as u64 > maximum_bytes {
            return Err(FspError::FileTooLarge);
        }
        Ok(bytes)
    }

    fn file_size(&self, path: &str) -> Result<u64, FspError> {
        let path = normalize_fsp_path(path)?;
        self.files.get(&path).map(|bytes| bytes.len() as u64).ok_or(FspError::NotFound)
    }

    fn read_file_range(
        &self,
        path: &str,
        offset: u64,
        maximum_bytes: u64,
    ) -> Result<Vec<u8>, FspError> {
        let path = normalize_fsp_path(path)?;
        let file = self.files.get(&path).ok_or(FspError::NotFound)?;
        let size = file.len() as u64;
        if offset > size { return Err(FspError::InvalidOffset); }
        let count = usize::try_from(maximum_bytes.min(size - offset))
            .map_err(|_| FspError::FileTooLarge)?;
        let start = usize::try_from(offset).map_err(|_| FspError::InvalidOffset)?;
        let end = start.checked_add(count).ok_or(FspError::InvalidOffset)?;
        let mut output = Vec::new();
        output.try_reserve_exact(count).map_err(|_| FspError::AllocationFailure)?;
        output.extend_from_slice(&file[start..end]);
        Ok(output)
    }

    fn read_directory(&self, path: &str) -> Result<Vec<FspDirectoryEntry>, FspError> {
        let path = normalize_fsp_path(path)?;
        if !path.is_empty() && self.entry_type(&path)? != FspEntryType::Directory {
            return Err(FspError::NotDirectory);
        }
        let prefix = if path.is_empty() { String::new() } else { path + "/" };
        let mut result: Vec<FspDirectoryEntry> = Vec::new();
        for file in self.files.keys() {
            let Some(rest) = file.strip_prefix(&prefix) else { continue; };
            let Some((name, _)) = rest.split_once('/') else {
                if result.iter().all(|entry| entry.name != rest) {
                    let bytes = self.files.get(file).ok_or(FspError::BackendFailure)?;
                    result.try_reserve(1).map_err(|_| FspError::AllocationFailure)?;
                    result.push(FspDirectoryEntry {
                        name: rest.to_owned(),
                        entry_type: FspEntryType::File,
                        file_size: bytes.len() as u64,
                    });
                }
                continue;
            };
            if result.iter().all(|entry| entry.name != name) {
                result.try_reserve(1).map_err(|_| FspError::AllocationFailure)?;
                result.push(FspDirectoryEntry {
                    name: name.to_owned(),
                    entry_type: FspEntryType::Directory,
                    file_size: 0,
                });
            }
        }
        result.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        Ok(result)
    }
}

pub fn abi_self_check() -> bool {
    HORIZON_DIRECTORY_ENTRY_SIZE == 0x310
        && HORIZON_DIRECTORY_ENTRY_NAME_SIZE == 0x301
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_normalization_rejects_traversal_and_accepts_root() {
        assert_eq!(normalize_fsp_path(""), Ok(String::new()));
        assert_eq!(normalize_fsp_path("/"), Ok(String::new()));
        assert_eq!(normalize_fsp_path("/a/b/"), Ok("a/b".to_owned()));
        assert_eq!(normalize_fsp_path("a/b"), Ok("a/b".to_owned()));
        for path in ["../secret", "a/../secret", "a//b", "a\\b", "//absolute", "bad\0path"] {
            assert_eq!(normalize_fsp_path(path), Err(FspError::InvalidPath), "{path:?}");
        }
    }

    #[test]
    fn pointer_path_decoder_requires_zero_padding() {
        assert_eq!(decode_fsp_path_buffer(b"data/file.bin\0\0"), Ok("data/file.bin".to_owned()));
        assert_eq!(decode_fsp_path_buffer(b"data\0x"), Err(FspError::InvalidPath));
    }

    #[test]
    fn memory_backend_enumerates_direct_children_and_streams_shared_files() {
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("romfs/data/a.bin", Arc::<[u8]>::from(&b"abc"[..])).unwrap();
        backend.insert_file("romfs/data/sub/b.bin", Arc::<[u8]>::from(&b"de"[..])).unwrap();
        let entries = backend.read_directory("romfs/data").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "a.bin");
        assert_eq!(entries[0].entry_type, FspEntryType::File);
        assert_eq!(entries[0].file_size, 3);
        assert_eq!(entries[1].name, "sub");
        assert_eq!(entries[1].entry_type, FspEntryType::Directory);
        assert_eq!(&*backend.read_file("romfs/data/a.bin", 3).unwrap(), b"abc");
        assert_eq!(backend.read_file("romfs/data/a.bin", 2), Err(FspError::FileTooLarge));
    }

    #[test]
    fn memory_backend_reads_bounded_file_ranges() {
        let mut backend = FspMemoryBackend::new();
        backend.insert_file("assets/data.bin", Arc::<[u8]>::from(&b"0123456789"[..])).unwrap();
        assert_eq!(backend.file_size("assets/data.bin"), Ok(10));
        assert_eq!(backend.read_file_range("assets/data.bin", 3, 4), Ok(b"3456".to_vec()));
        assert_eq!(backend.read_file_range("assets/data.bin", 10, 4), Ok(Vec::new()));
        assert_eq!(backend.read_file_range("assets/data.bin", 11, 4), Err(FspError::InvalidOffset));
    }

    #[test]
    fn directory_entry_encoding_matches_horizon_layout() {
        let entry = FspDirectoryEntry {
            name: "asset.bin".to_owned(),
            entry_type: FspEntryType::File,
            file_size: 0x1234,
        };
        let mut bytes = [0u8; HORIZON_DIRECTORY_ENTRY_SIZE];
        encode_directory_entry(&entry, &mut bytes).unwrap();
        assert_eq!(&bytes[..9], b"asset.bin");
        assert_eq!(bytes[0x304], 1);
        assert_eq!(u64::from_le_bytes(bytes[0x308..0x310].try_into().unwrap()), 0x1234);
    }
}
