//! Bounded, read-only package archive readers.
//!
//! Sources are random-access and must remain immutable for the lifetime of a
//! parsed archive. Android file-descriptor and host-file adapters can implement
//! ReadAt without loading multi-gigabyte NSP/XCI files into memory.

pub mod hfs0;
pub mod pfs0;
pub mod xci;
pub mod xci_package_source;

/// Bounded sequential-read size tuned for Android UFS 2.2 package loading.
/// It limits scratch memory to 1 MiB while reducing small-read/syscall overhead.
pub const PREFERRED_STORAGE_IO_CHUNK_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceReadError {
    SourceChanged,
    OutOfBounds,
    ReadFailed,
}

/// Random-access read-only input used by package parsers.
pub trait ReadAt {
    fn len(&self) -> u64;

    /// Return true when the source has no readable bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Return false when the underlying object has changed since it was opened.
    /// Implementations backed by mutable sources should bind this to an
    /// identity/version check, not merely compare file size.
    fn is_stable(&self) -> bool {
        true
    }

    /// Read exactly output.len() bytes at offset or return an error.
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError>;

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if !self.is_stable() || self.len() != expected_source_len {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > expected_source_len || requested > expected_source_len - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        self.read_at(offset, output)?;
        if !self.is_stable() || self.len() != expected_source_len {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

/// Shared immutable package sources preserve the underlying adapter's stability
/// and exact-read checks while allowing title runtimes and guest FSP handles to
/// pin one open descriptor without copying the package.
impl<T: ReadAt + ?Sized> ReadAt for std::sync::Arc<T> {
    fn len(&self) -> u64 {
        self.as_ref().len()
    }

    fn is_stable(&self) -> bool {
        self.as_ref().is_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        self.as_ref().read_at(offset, output)
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        self.as_ref().read_exact_at(offset, output, expected_source_len)
    }
}

/// In-memory adapter primarily useful for tests and small metadata buffers.
pub struct SliceSource<'a> {
    bytes: &'a [u8],
}

impl<'a> SliceSource<'a> {
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }
}

impl ReadAt for SliceSource<'_> {
    fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
        let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
        let source = self.bytes.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
        output.copy_from_slice(source);
        Ok(())
    }
}

/// Immutable snapshot of a regular file's identity and modification times.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileFingerprint {
    device: u64,
    inode: u64,
    size: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

#[cfg(unix)]
impl FileFingerprint {
    fn read(file: &std::fs::File) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified_seconds: metadata.mtime(),
            modified_nanoseconds: metadata.mtime_nsec(),
            changed_seconds: metadata.ctime(),
            changed_nanoseconds: metadata.ctime_nsec(),
        })
    }
}

/// Random-access file source that detects replacement, truncation, extension,
/// and ordinary in-place modifications while parsing or streaming entries.
#[cfg(unix)]
pub struct FileSource {
    file: std::fs::File,
    fingerprint: FileFingerprint,
}

#[cfg(unix)]
impl FileSource {
    pub fn open(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Self::from_file(std::fs::File::open(path)?)
    }

    pub fn from_file(file: std::fs::File) -> std::io::Result<Self> {
        let fingerprint = FileFingerprint::read(&file)?;
        Ok(Self { file, fingerprint })
    }

    pub fn as_file(&self) -> &std::fs::File {
        &self.file
    }
}

#[cfg(unix)]
impl ReadAt for FileSource {
    fn len(&self) -> u64 {
        self.fingerprint.size
    }

    fn is_stable(&self) -> bool {
        FileFingerprint::read(&self.file)
            .map(|current| current == self.fingerprint)
            .unwrap_or(false)
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        <Self as ReadAt>::read_exact_at(self, offset, output, self.fingerprint.size)
    }

    /// Avoid the default trait wrapper's nested calls to read_at: FileSource
    /// verifies its fingerprint once before and once after the positional read.
    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.fingerprint.size || !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.fingerprint.size || requested > self.fingerprint.size - offset {
            return Err(SourceReadError::OutOfBounds);
        }

        use std::os::unix::fs::FileExt;
        let mut consumed = 0usize;
        while consumed < output.len() {
            let position = offset
                .checked_add(consumed as u64)
                .ok_or(SourceReadError::OutOfBounds)?;
            let amount = self.file.read_at(&mut output[consumed..], position)
                .map_err(|_| SourceReadError::ReadFailed)?;
            if amount == 0 {
                return Err(SourceReadError::ReadFailed);
            }
            consumed += amount;
        }
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EntryNameError {
    Invalid,
    AllocationFailure,
}

pub(crate) fn safe_entry_name(bytes: &[u8]) -> Result<String, EntryNameError> {
    if bytes.is_empty() {
        return Err(EntryNameError::Invalid);
    }
    let name = core::str::from_utf8(bytes).map_err(|_| EntryNameError::Invalid)?;
    if name == "." || name == ".." {
        return Err(EntryNameError::Invalid);
    }
    if name.bytes().any(|byte| byte < 0x20 || byte == 0x7f || byte == b'/' || byte == 92) {
        return Err(EntryNameError::Invalid);
    }
    try_clone_string(name).map_err(|_| EntryNameError::AllocationFailure)
}

/// Duplicate a string without invoking an infallible allocator path.
pub(crate) fn try_clone_string(value: &str) -> Result<String, ()> {
    let mut owned = String::new();
    owned.try_reserve_exact(value.len()).map_err(|_| ())?;
    owned.push_str(value);
    Ok(owned)
}

pub(crate) fn read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub(crate) fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

pub(crate) fn bounded_vec(length: usize) -> Result<Vec<u8>, ()> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| ())?;
    bytes.resize(length, 0);
    Ok(bytes)
}

#[cfg(test)]
mod file_source_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn file_source_reads_bounded_ranges_without_materializing_file() {
        use std::fs::OpenOptions;
        let path = std::env::temp_dir().join(format!(
            "peanuts-package-source-{}-{}.bin",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(&path).unwrap();
        file.write_all(b"random-access-package").unwrap();
        drop(file);

        let source = FileSource::open(&path).unwrap();
        assert_eq!(source.len(), 21);
        let mut bytes = [0u8; 6];
        source.read_exact_at(7, &mut bytes, 21).unwrap();
        assert_eq!(&bytes, b"access");
        assert_eq!(source.read_at(20, &mut bytes), Err(SourceReadError::OutOfBounds));

        drop(source);
        std::fs::remove_file(path).unwrap();
    }
}


#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn bounded_metadata_buffer_rejects_capacity_overflow() {
        assert!(bounded_vec(usize::MAX).is_err());
    }

    #[test]
    fn safe_entry_name_rejects_paths_controls_and_invalid_utf8() {
        assert_eq!(safe_entry_name(b""), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(b"."), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(b".."), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(b"../outside"), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(b"folder\\file"), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(b"bad\x7fname"), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name(&[0xff, 0xfe]), Err(EntryNameError::Invalid));
        assert_eq!(safe_entry_name("programme-é.nca".as_bytes()).unwrap(), "programme-é.nca");
    }

    #[test]
    fn fallible_string_copy_preserves_empty_and_utf8_values() {
        assert_eq!(try_clone_string("").unwrap(), "");
        assert_eq!(try_clone_string("content-é.nca").unwrap(), "content-é.nca");
    }
}
