//! Bounded Rust parser for Nintendo Switch NSO0 executable modules.
//!
//! This phase inspects NSO metadata and exposes only uncompressed segments as
//! bounded ReadAt views. LZ4 and ZBIC decompression and guest process startup are
//! intentionally separate work; compressed bytes are never mislabeled as ELF
//! or executable plaintext.

use crate::package::{bounded_vec, ReadAt, SourceReadError};
use crate::sha256::Sha256;

pub const NSO_HEADER_SIZE: usize = 0x100;
pub const NSO_SEGMENT_COUNT: usize = 3;
pub const NSO_HASH_SIZE: usize = 32;
pub const NSO_HASH_CHUNK_SIZE: usize = 64 * 1024;

const FLAG_TEXT_COMPRESSED: u32 = 1 << 0;
const FLAG_RODATA_COMPRESSED: u32 = 1 << 1;
const FLAG_DATA_COMPRESSED: u32 = 1 << 2;
const FLAG_TEXT_HASH: u32 = 1 << 3;
const FLAG_RODATA_HASH: u32 = 1 << 4;
const FLAG_DATA_HASH: u32 = 1 << 5;
const FLAG_EXECUTE_ONLY: u32 = 1 << 6;
const FLAG_ZBIC_COMPRESSION: u32 = 1 << 7;
const KNOWN_FLAGS: u32 = 0xff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum NsoSegmentKind {
    Text = 0,
    Rodata = 1,
    Data = 2,
}

impl NsoSegmentKind {
    pub const ALL: [Self; NSO_SEGMENT_COUNT] = [Self::Text, Self::Rodata, Self::Data];

    fn descriptor_offset(self) -> usize {
        0x10 + (self as usize) * 0x10
    }

    fn compressed_size_offset(self) -> usize {
        0x60 + (self as usize) * 4
    }

    fn hash_offset(self) -> usize {
        0xa0 + (self as usize) * NSO_HASH_SIZE
    }

    fn compressed_flag(self) -> u32 {
        match self {
            Self::Text => FLAG_TEXT_COMPRESSED,
            Self::Rodata => FLAG_RODATA_COMPRESSED,
            Self::Data => FLAG_DATA_COMPRESSED,
        }
    }

    fn hash_flag(self) -> u32 {
        match self {
            Self::Text => FLAG_TEXT_HASH,
            Self::Rodata => FLAG_RODATA_HASH,
            Self::Data => FLAG_DATA_HASH,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Text => ".text",
            Self::Rodata => ".rodata",
            Self::Data => ".data",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NsoExtent {
    /// Offset relative to the uncompressed .rodata memory region.
    pub offset: u32,
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NsoSegment {
    pub kind: NsoSegmentKind,
    pub file_offset: u64,
    pub memory_offset: u64,
    pub memory_size: u64,
    pub stored_size: u64,
    pub compressed: bool,
    pub hash_checked: bool,
    pub sha256: [u8; NSO_HASH_SIZE],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NsoHeader {
    pub version: u32,
    pub flags: u32,
    pub execute_only_memory: bool,
    pub uses_zbic_compression: bool,
    pub module_name_offset: u64,
    pub module_name_size: u64,
    pub module_id: [u8; NSO_HASH_SIZE],
    pub bss_size: u64,
    pub embedded: NsoExtent,
    pub dynstr: NsoExtent,
    pub dynsym: NsoExtent,
    pub segments: [NsoSegment; NSO_SEGMENT_COUNT],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoError {
    SourceChanged,
    HeaderTooSmall,
    HeaderReadFailed,
    InvalidMagic,
    UnsupportedVersion(u32),
    NonZeroReservedField,
    UnknownFlags(u32),
    EmptyTextSegment,
    InvalidSegmentRange(NsoSegmentKind),
    FileSegmentsOverlap,
    MemorySegmentsOverlap,
    BssOverlapsMemory,
    InvalidMetadataExtent,
    UnsupportedCompression(NsoSegmentKind),
    HashMismatch(NsoSegmentKind),
    AllocationFailure,
    SegmentReadFailed,
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn ranges_overlap(lhs_start: u64, lhs_size: u64, rhs_start: u64, rhs_size: u64) -> bool {
    lhs_size != 0
        && rhs_size != 0
        && lhs_start < rhs_start.saturating_add(rhs_size)
        && rhs_start < lhs_start.saturating_add(lhs_size)
}

fn parse_extent(bytes: &[u8], offset: usize, rodata_size: u64) -> Result<NsoExtent, NsoError> {
    let extent = NsoExtent {
        offset: read_u32(bytes, offset),
        size: read_u32(bytes, offset + 4),
    };
    if u64::from(extent.offset) > rodata_size
        || u64::from(extent.size) > rodata_size.saturating_sub(u64::from(extent.offset))
    {
        return Err(NsoError::InvalidMetadataExtent);
    }
    Ok(extent)
}

/// Parses an NSO0 file without allocating based on untrusted segment sizes.
pub struct NsoArchive<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    header: NsoHeader,
}

impl<'a> NsoArchive<'a> {
    pub fn parse(source: &'a dyn ReadAt) -> Result<Self, NsoError> {
        if !source.is_stable() {
            return Err(NsoError::SourceChanged);
        }
        let source_len = source.len();
        if source_len < NSO_HEADER_SIZE as u64 {
            return Err(NsoError::HeaderTooSmall);
        }

        let mut bytes = [0u8; NSO_HEADER_SIZE];
        source
            .read_exact_at(0, &mut bytes, source_len)
            .map_err(|error| match error {
                SourceReadError::SourceChanged => NsoError::SourceChanged,
                _ => NsoError::HeaderReadFailed,
            })?;

        if &bytes[0..4] != b"NSO0" {
            return Err(NsoError::InvalidMagic);
        }
        let version = read_u32(&bytes, 0x04);
        if version != 0 {
            return Err(NsoError::UnsupportedVersion(version));
        }
        if read_u32(&bytes, 0x08) != 0 || bytes[0x6c..0x88].iter().any(|byte| *byte != 0) {
            return Err(NsoError::NonZeroReservedField);
        }

        let flags = read_u32(&bytes, 0x0c);
        if flags & !KNOWN_FLAGS != 0 {
            return Err(NsoError::UnknownFlags(flags & !KNOWN_FLAGS));
        }

        let mut module_id = [0u8; NSO_HASH_SIZE];
        module_id.copy_from_slice(&bytes[0x40..0x60]);

        let mut segments = [NsoSegment {
            kind: NsoSegmentKind::Text,
            file_offset: 0,
            memory_offset: 0,
            memory_size: 0,
            stored_size: 0,
            compressed: false,
            hash_checked: false,
            sha256: [0; NSO_HASH_SIZE],
        }; NSO_SEGMENT_COUNT];

        for kind in NsoSegmentKind::ALL {
            let descriptor = kind.descriptor_offset();
            let file_offset = u64::from(read_u32(&bytes, descriptor));
            let memory_offset = u64::from(read_u32(&bytes, descriptor + 4));
            let memory_size = u64::from(read_u32(&bytes, descriptor + 8));
            let compressed = flags & kind.compressed_flag() != 0;
            let hash_checked = flags & kind.hash_flag() != 0;
            let stored_size = if compressed {
                u64::from(read_u32(&bytes, kind.compressed_size_offset()))
            } else {
                memory_size
            };
            let end = file_offset.checked_add(stored_size);
            let memory_end = memory_offset.checked_add(memory_size);
            if memory_end.is_none()
                || memory_end.unwrap() > (u64::from(u32::MAX) + 1)
                || end.is_none()
                || (stored_size != 0
                    && (file_offset < NSO_HEADER_SIZE as u64 || end.unwrap() > source_len))
                || (memory_size == 0 && stored_size != 0)
                || (memory_size != 0 && stored_size == 0)
            {
                return Err(NsoError::InvalidSegmentRange(kind));
            }

            let mut sha256 = [0u8; NSO_HASH_SIZE];
            let hash_offset = kind.hash_offset();
            sha256.copy_from_slice(&bytes[hash_offset..hash_offset + NSO_HASH_SIZE]);
            segments[kind as usize] = NsoSegment {
                kind,
                file_offset,
                memory_offset,
                memory_size,
                stored_size,
                compressed,
                hash_checked,
                sha256,
            };
        }

        if segments[NsoSegmentKind::Text as usize].memory_size == 0 {
            return Err(NsoError::EmptyTextSegment);
        }

        for lhs in 0..NSO_SEGMENT_COUNT {
            for rhs in (lhs + 1)..NSO_SEGMENT_COUNT {
                let left = segments[lhs];
                let right = segments[rhs];
                if ranges_overlap(left.file_offset, left.stored_size, right.file_offset, right.stored_size) {
                    return Err(NsoError::FileSegmentsOverlap);
                }
                if ranges_overlap(left.memory_offset, left.memory_size, right.memory_offset, right.memory_size) {
                    return Err(NsoError::MemorySegmentsOverlap);
                }
            }
        }

        let bss_size = u64::from(read_u32(&bytes, 0x3c));
        let data = segments[NsoSegmentKind::Data as usize];
        let bss_start = data.memory_offset.checked_add(data.memory_size)
            .ok_or(NsoError::BssOverlapsMemory)?;
        if bss_start.checked_add(bss_size).is_none()
            || bss_start + bss_size > (u64::from(u32::MAX) + 1)
        {
            return Err(NsoError::BssOverlapsMemory);
        }
        if segments.iter().any(|segment| {
            ranges_overlap(bss_start, bss_size, segment.memory_offset, segment.memory_size)
        }) {
            return Err(NsoError::BssOverlapsMemory);
        }

        let rodata_size = segments[NsoSegmentKind::Rodata as usize].memory_size;
        let embedded = parse_extent(&bytes, 0x88, rodata_size)?;
        let dynstr = parse_extent(&bytes, 0x90, rodata_size)?;
        let dynsym = parse_extent(&bytes, 0x98, rodata_size)?;

        let module_name_offset = u64::from(read_u32(&bytes, 0x1c));
        let module_name_size = u64::from(read_u32(&bytes, 0x2c));
        if module_name_size != 0 {
            if module_name_offset < NSO_HEADER_SIZE as u64
                || module_name_offset > source_len
                || module_name_size > source_len - module_name_offset
                || segments.iter().any(|segment| {
                    ranges_overlap(
                        module_name_offset,
                        module_name_size,
                        segment.file_offset,
                        segment.stored_size,
                    )
                })
            {
                return Err(NsoError::InvalidMetadataExtent);
            }

            // The format defines this as a null-terminated name including its
            // terminator. Check the last byte with a one-byte bounded read.
            let terminator_offset = module_name_offset
                .checked_add(module_name_size - 1)
                .ok_or(NsoError::InvalidMetadataExtent)?;
            let mut terminator = [0u8; 1];
            source
                .read_exact_at(terminator_offset, &mut terminator, source_len)
                .map_err(|error| match error {
                    SourceReadError::SourceChanged => NsoError::SourceChanged,
                    _ => NsoError::InvalidMetadataExtent,
                })?;
            if terminator[0] != 0 {
                return Err(NsoError::InvalidMetadataExtent);
            }
        }

        if !source.is_stable() || source.len() != source_len {
            return Err(NsoError::SourceChanged);
        }

        Ok(Self {
            source,
            source_len,
            header: NsoHeader {
                version,
                flags,
                execute_only_memory: flags & FLAG_EXECUTE_ONLY != 0,
                uses_zbic_compression: flags & FLAG_ZBIC_COMPRESSION != 0,
                module_name_offset,
                module_name_size,
                module_id,
                bss_size,
                embedded,
                dynstr,
                dynsym,
                segments,
            },
        })
    }

    pub fn header(&self) -> &NsoHeader {
        &self.header
    }

    pub fn segment(&self, kind: NsoSegmentKind) -> &NsoSegment {
        &self.header.segments[kind as usize]
    }

    /// Opens a zero-copy ReadAt view only for an uncompressed segment.
    pub fn uncompressed_segment_source(
        &self,
        kind: NsoSegmentKind,
    ) -> Result<NsoSegmentSource<'a>, NsoError> {
        let segment = self.segment(kind);
        if segment.compressed {
            return Err(NsoError::UnsupportedCompression(kind));
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }
        Ok(NsoSegmentSource {
            source: self.source,
            source_len: self.source_len,
            file_offset: segment.file_offset,
            size: segment.memory_size,
        })
    }

    /// Checks every hash whose NSO header requests verification.
    ///
    /// Uncompressed segments are hashed in bounded chunks. Compressed segments
    /// are rejected here until their decompression pipeline exists.
    pub fn verify_declared_hashes(&self) -> Result<usize, NsoError> {
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }
        let mut verified = 0usize;
        let mut buffer = bounded_vec(NSO_HASH_CHUNK_SIZE).map_err(|_| NsoError::AllocationFailure)?;

        for kind in NsoSegmentKind::ALL {
            let segment = self.segment(kind);
            if !segment.hash_checked {
                continue;
            }
            if segment.compressed {
                return Err(NsoError::UnsupportedCompression(kind));
            }

            let mut hasher = Sha256::new();
            let mut consumed = 0u64;
            while consumed < segment.memory_size {
                let amount = usize::try_from(
                    (segment.memory_size - consumed).min(NSO_HASH_CHUNK_SIZE as u64),
                ).map_err(|_| NsoError::SegmentReadFailed)?;
                let chunk = &mut buffer[..amount];
                let absolute = segment.file_offset.checked_add(consumed)
                    .ok_or(NsoError::InvalidSegmentRange(kind))?;
                self.source
                    .read_exact_at(absolute, chunk, self.source_len)
                    .map_err(|error| match error {
                        SourceReadError::SourceChanged => NsoError::SourceChanged,
                        _ => NsoError::SegmentReadFailed,
                    })?;
                hasher.update(chunk);
                consumed += amount as u64;
            }

            if hasher.finalize() != segment.sha256 {
                return Err(NsoError::HashMismatch(kind));
            }
            verified += 1;
        }

        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }
        Ok(verified)
    }
}

/// Bounded, zero-copy view of one uncompressed NSO segment.
pub struct NsoSegmentSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    file_offset: u64,
    size: u64,
}

impl ReadAt for NsoSegmentSource<'_> {
    fn len(&self) -> u64 {
        if self.is_stable() { self.size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.size || requested > self.size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.file_offset.checked_add(offset).ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source_len)?;
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }
}

pub fn abi_self_check() -> bool {
    NSO_HEADER_SIZE == 0x100
        && NSO_SEGMENT_COUNT == 3
        && NSO_HASH_SIZE == 0x20
        && FLAG_ZBIC_COMPRESSION == 0x80
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x10c];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x10, 0x100);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, 4);
        put32(&mut bytes, 0x20, 0x104);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, 4);
        put32(&mut bytes, 0x30, 0x108);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, 4);
        put32(&mut bytes, 0x3c, 0x80);
        put32(&mut bytes, 0x0c, 0x3f);
        bytes[0x100..0x104].copy_from_slice(b"TEXT");
        bytes[0x104..0x108].copy_from_slice(b"RODT");
        bytes[0x108..0x10c].copy_from_slice(b"DATA");
        for index in 0..3 {
            let start = 0x100 + index * 4;
            let digest = crate::sha256::digest(&bytes[start..start + 4]);
            let hash_offset = 0xa0 + index * 0x20;
            bytes[hash_offset..hash_offset + 0x20].copy_from_slice(&digest);
        }
        bytes
    }

    #[test]
    fn parses_header_and_exposes_bounded_uncompressed_segments() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(archive.header().flags, 0x3f);
        assert_eq!(archive.header().bss_size, 0x80);
        assert_eq!(archive.header().segments.len(), 3);
        let text = archive.uncompressed_segment_source(NsoSegmentKind::Text).unwrap();
        let mut output = [0u8; 4];
        text.read_at(0, &mut output).unwrap();
        assert_eq!(&output, b"TEXT");
        assert_eq!(text.read_at(1, &mut output), Err(SourceReadError::OutOfBounds));
        assert_eq!(archive.verify_declared_hashes().unwrap(), 3);
    }

    #[test]
    fn rejects_bad_magic_version_reserved_and_unknown_flags() {
        let mut bytes = fixture();
        bytes[..4].copy_from_slice(b"BAD!");
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidMagic));
        bytes = fixture();
        put32(&mut bytes, 0x04, 1);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::UnsupportedVersion(1)));
        bytes = fixture();
        put32(&mut bytes, 0x08, 1);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::NonZeroReservedField));
        bytes = fixture();
        put32(&mut bytes, 0x0c, 0x100);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::UnknownFlags(0x100)));
    }

    #[test]
    fn rejects_truncated_and_overlapping_segment_file_ranges() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x10, 0x10);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidSegmentRange(NsoSegmentKind::Text)));
        bytes = fixture();
        put32(&mut bytes, 0x20, 0x102);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::FileSegmentsOverlap));
    }

    #[test]
    fn rejects_overlapping_memory_ranges_and_bss_collision() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x24, 2);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::MemorySegmentsOverlap));
        bytes = fixture();
        put32(&mut bytes, 0x14, 0x2004);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::BssOverlapsMemory));
    }

    #[test]
    fn compressed_segments_are_detected_but_never_exposed_as_plaintext() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x0c, 0x3f | FLAG_TEXT_COMPRESSED);
        put32(&mut bytes, 0x60, 4);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert!(archive.segment(NsoSegmentKind::Text).compressed);
        assert_eq!(
            archive.uncompressed_segment_source(NsoSegmentKind::Text).err(),
            Some(NsoError::UnsupportedCompression(NsoSegmentKind::Text))
        );
        assert_eq!(
            archive.verify_declared_hashes(),
            Err(NsoError::UnsupportedCompression(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn rejects_bad_hash_and_invalid_rodata_metadata_extents() {
        let mut bytes = fixture();
        bytes[0x100] ^= 1;
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(archive.verify_declared_hashes(), Err(NsoError::HashMismatch(NsoSegmentKind::Text)));
        bytes = fixture();
        put32(&mut bytes, 0x90, 8);
        put32(&mut bytes, 0x94, 1);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidMetadataExtent));
    }

    #[test]
    fn accepts_non_overlapping_null_terminated_module_name() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x1c, 0x10c);
        put32(&mut bytes, 0x2c, 4);
        bytes.extend_from_slice(b"mod\\0");
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(archive.header().module_name_offset, 0x10c);
        assert_eq!(archive.header().module_name_size, 4);
    }

    #[test]
    fn rejects_module_name_out_of_bounds_unterminated_or_overlapping_segments() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x1c, 0x10b);
        put32(&mut bytes, 0x2c, 8);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidMetadataExtent));

        bytes = fixture();
        put32(&mut bytes, 0x1c, 0x10c);
        put32(&mut bytes, 0x2c, 4);
        bytes.extend_from_slice(b"modx");
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidMetadataExtent));

        bytes = fixture();
        put32(&mut bytes, 0x1c, 0x108);
        put32(&mut bytes, 0x2c, 4);
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::InvalidMetadataExtent));
    }

    #[test]
    fn rejects_nonzero_reserved_header_region() {
        let mut bytes = fixture();
        bytes[0x6c] = 1;
        assert_eq!(NsoArchive::parse(&SliceSource::new(&bytes)).err(), Some(NsoError::NonZeroReservedField));
    }
}
