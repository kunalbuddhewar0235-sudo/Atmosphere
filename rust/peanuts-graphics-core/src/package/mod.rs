//! Bounded, read-only package archive readers.
//!
//! Sources are random-access and must remain immutable for the lifetime of a
//! parsed archive. Android file-descriptor and host-file adapters can implement
//! ReadAt without loading multi-gigabyte NSP/XCI files into memory.

pub mod hfs0;
pub mod pfs0;
pub mod xci;
pub mod ffi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceReadError {
    SourceChanged,
    OutOfBounds,
    ReadFailed,
}

/// Random-access read-only input used by package parsers.
pub trait ReadAt {
    fn len(&self) -> u64;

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

/// POSIX helpers used only by the Android/Unix storage boundary. The file
/// descriptor passed by SAF remains owned by the caller; the Rust source first
/// duplicates it and owns only that duplicate.
#[cfg(unix)]
unsafe extern "C" {
    fn dup(file_descriptor: std::os::raw::c_int) -> std::os::raw::c_int;
    fn lseek(
        file_descriptor: std::os::raw::c_int,
        offset: i64,
        whence: std::os::raw::c_int,
    ) -> i64;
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
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "random-access package source must be a regular file",
            ));
        }
        let fingerprint = FileFingerprint::read(&file)?;
        Ok(Self { file, fingerprint })
    }

    /// Duplicate a borrowed SAF/Android descriptor and wrap it in a stable
    /// positional-read source. dup() preserves the caller's ownership;
    /// lseek(fd, 0, SEEK_CUR) verifies seekability without changing the
    /// shared file position. read_at() then uses pread via FileExt.
    ///
    /// Pipes, sockets, directories and other non-regular descriptors are
    /// rejected immediately because the PFS0/HFS0 parsers require random
    /// access and must not silently treat a sequential provider as a file.
    pub fn from_borrowed_fd(
        file_descriptor: std::os::fd::RawFd,
    ) -> std::io::Result<Self> {
        use std::os::fd::{AsRawFd, FromRawFd};

        if file_descriptor < 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid package file descriptor",
            ));
        }
        let duplicate = unsafe { dup(file_descriptor) };
        if duplicate < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: dup returned a new descriptor owned by this function. File
        // takes ownership and closes only the duplicate on drop.
        let file = unsafe { std::fs::File::from_raw_fd(duplicate) };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "package descriptor is not a regular file",
            ));
        }
        // SEEK_CUR with a zero offset is a pure query; it does not alter the
        // shared descriptor position. It rejects pipe/socket-style sources
        // even on providers whose descriptor metadata looks file-like.
        const SEEK_CUR: std::os::raw::c_int = 1;
        let current_position = unsafe { lseek(file.as_raw_fd(), 0, SEEK_CUR) };
        if current_position < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Self::from_file(file)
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
        use std::os::unix::fs::FileExt;

        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.fingerprint.size
            || requested > self.fingerprint.size - offset
        {
            return Err(SourceReadError::OutOfBounds);
        }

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

pub(crate) fn safe_entry_name(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let name = core::str::from_utf8(bytes).ok()?;
    if name == "." || name == ".." {
        return None;
    }
    if name.bytes().any(|byte| byte < 0x20 || byte == 0x7f || byte == b'/' || byte == b'\\') {
        return None;
    }
    Some(name.to_owned())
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

    #[cfg(unix)]
    #[test]
    fn borrowed_fd_source_duplicates_regular_file_and_preserves_shared_offset() {
        use std::io::{Seek, SeekFrom, Write};
        use std::os::fd::AsRawFd;

        let path = std::env::temp_dir().join(format!(
            "peanuts-package-fd-source-{}-{}.bin",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let mut original = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        original.write_all(b"0123456789-package").unwrap();
        original.seek(SeekFrom::Start(6)).unwrap();

        let source = FileSource::from_borrowed_fd(original.as_raw_fd()).unwrap();
        assert_eq!(original.stream_position().unwrap(), 6);
        let mut bytes = [0u8; 7];
        source.read_at(7, &mut bytes).unwrap();
        assert_eq!(&bytes, b"package");
        assert!(source.is_stable());

        drop(source);
        assert_eq!(original.stream_position().unwrap(), 6);
        assert_eq!(original.metadata().unwrap().len(), 18);
        drop(original);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn borrowed_fd_source_rejects_pipes_and_directories_without_taking_ownership() {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;

        let (socket, _peer) = UnixStream::pair().unwrap();
        assert!(FileSource::from_borrowed_fd(socket.as_raw_fd()).is_err());

        let directory = std::fs::File::open(std::env::temp_dir()).unwrap();
        assert!(FileSource::from_borrowed_fd(directory.as_raw_fd()).is_err());

        // Both original descriptors remain owned and usable after rejection.
        assert!(directory.metadata().unwrap().is_dir());
        assert!(socket.peer_addr().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn borrowed_fd_source_detects_mutation_after_duplicate() {
        use std::io::{Seek, SeekFrom, Write};
        use std::os::fd::AsRawFd;

        let path = std::env::temp_dir().join(format!(
            "peanuts-package-fd-mutation-{}-{}.bin",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let mut original = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        original.write_all(b"immutable-snapshot").unwrap();
        let source = FileSource::from_borrowed_fd(original.as_raw_fd()).unwrap();
        original.seek(SeekFrom::Start(0)).unwrap();
        original.write_all(b"changed-snapshot").unwrap();
        original.flush().unwrap();
        assert!(!source.is_stable());

        drop(source);
        drop(original);
        std::fs::remove_file(path).unwrap();
    }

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
