//! Bounded, read-only package archive readers.
//!
//! Sources are random-access and must remain immutable for the lifetime of a
//! parsed archive. Android file-descriptor and host-file adapters can implement
//! ReadAt without loading multi-gigabyte NSP/XCI files into memory.

pub mod hfs0;
pub mod pfs0;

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
