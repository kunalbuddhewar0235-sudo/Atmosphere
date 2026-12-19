//! Bounded Rust parser for Nintendo Switch NSO0 executable modules.
//!
//! This phase inspects NSO metadata, exposes uncompressed segments as bounded
//! ReadAt views, and decodes bounded LZ4 segments. ZBIC decoding, guest mapping,
 //! and process startup remain separate work; compressed bytes are never
 //! mislabeled as executable plaintext.

use crate::package::{bounded_vec, ReadAt, SourceReadError};
use crate::sha256::Sha256;

pub const NSO_HEADER_SIZE: usize = 0x100;
pub const NSO_SEGMENT_COUNT: usize = 3;
pub const NSO_HASH_SIZE: usize = 32;
pub const NSO_HASH_CHUNK_SIZE: usize = 64 * 1024;
/// Temporary per-segment output ceiling until decoding can stream directly
/// into a budgeted guest-memory destination.
pub const NSO_MAX_DECOMPRESSED_SEGMENT_SIZE: u64 = 256 * 1024 * 1024;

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
    UnsupportedZbicCompression(NsoSegmentKind),
    SegmentNotCompressed(NsoSegmentKind),
    InvalidLz4Block(NsoSegmentKind),
    InvalidLz4Offset(NsoSegmentKind),
    DecompressedSizeMismatch(NsoSegmentKind),
    OutputLimitExceeded(NsoSegmentKind),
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

const NSO_LZ4_READ_BUFFER_SIZE: usize = 4096;

/// Fixed-buffer cursor over one bounded compressed NSO segment.
struct NsoLz4Cursor<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    start: u64,
    size: u64,
    position: u64,
    buffer_start: u64,
    buffer_len: usize,
    buffer: [u8; NSO_LZ4_READ_BUFFER_SIZE],
    kind: NsoSegmentKind,
}

impl<'a> NsoLz4Cursor<'a> {
    fn new(
        source: &'a dyn ReadAt,
        source_len: u64,
        start: u64,
        size: u64,
        kind: NsoSegmentKind,
    ) -> Self {
        Self {
            source,
            source_len,
            start,
            size,
            position: 0,
            buffer_start: u64::MAX,
            buffer_len: 0,
            buffer: [0; NSO_LZ4_READ_BUFFER_SIZE],
            kind,
        }
    }

    fn remaining(&self) -> u64 {
        self.size - self.position
    }

    fn ensure_buffer(&mut self) -> Result<(), NsoError> {
        if self.position >= self.size {
            return Err(NsoError::InvalidLz4Block(self.kind));
        }
        let buffer_end = self.buffer_start.saturating_add(self.buffer_len as u64);
        if self.position >= self.buffer_start && self.position < buffer_end {
            return Ok(());
        }

        let amount = usize::try_from(
            (self.size - self.position).min(NSO_LZ4_READ_BUFFER_SIZE as u64),
        )
        .map_err(|_| NsoError::InvalidLz4Block(self.kind))?;
        let absolute = self
            .start
            .checked_add(self.position)
            .ok_or(NsoError::InvalidLz4Block(self.kind))?;

        self.source
            .read_exact_at(absolute, &mut self.buffer[..amount], self.source_len)
            .map_err(|error| match error {
                SourceReadError::SourceChanged => NsoError::SourceChanged,
                _ => NsoError::SegmentReadFailed,
            })?;
        self.buffer_start = self.position;
        self.buffer_len = amount;
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8, NsoError> {
        self.ensure_buffer()?;
        let index = usize::try_from(self.position - self.buffer_start)
            .map_err(|_| NsoError::InvalidLz4Block(self.kind))?;
        let value = self.buffer[index];
        self.position += 1;
        Ok(value)
    }

    fn read_exact(&mut self, output: &mut [u8]) -> Result<(), NsoError> {
        let requested = u64::try_from(output.len())
            .map_err(|_| NsoError::InvalidLz4Block(self.kind))?;
        if requested > self.remaining() {
            return Err(NsoError::InvalidLz4Block(self.kind));
        }

        let mut written = 0usize;
        while written < output.len() {
            self.ensure_buffer()?;
            let buffer_offset = usize::try_from(self.position - self.buffer_start)
                .map_err(|_| NsoError::InvalidLz4Block(self.kind))?;
            let available = self.buffer_len - buffer_offset;
            let amount = available.min(output.len() - written);
            output[written..written + amount]
                .copy_from_slice(&self.buffer[buffer_offset..buffer_offset + amount]);
            written += amount;
            self.position += amount as u64;
        }
        Ok(())
    }
}

fn read_lz4_length(
    cursor: &mut NsoLz4Cursor<'_>,
    nibble: u8,
    base: usize,
    kind: NsoSegmentKind,
) -> Result<usize, NsoError> {
    let mut length = usize::from(nibble)
        .checked_add(base)
        .ok_or(NsoError::InvalidLz4Block(kind))?;
    if nibble == 0x0f {
        loop {
            let extension = usize::from(cursor.read_byte()?);
            length = length
                .checked_add(extension)
                .ok_or(NsoError::InvalidLz4Block(kind))?;
            if extension != 0xff {
                break;
            }
        }
    }
    Ok(length)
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

    /// Decompresses one LZ4-compressed segment into a caller-owned buffer.
    ///
    /// The destination must exactly match the segment's declared memory size.
    /// This method never allocates according to untrusted header sizes. When a
    /// segment hash is declared, the decompressed bytes are verified before
    /// success is returned; failed output is cleared before returning.
    ///
    /// ZBIC mode is deliberately rejected until its separate framing is known.
    pub fn decompress_lz4_segment_into(
        &self,
        kind: NsoSegmentKind,
        output: &mut [u8],
    ) -> Result<usize, NsoError> {
        let segment = self.segment(kind);
        if !segment.compressed {
            return Err(NsoError::SegmentNotCompressed(kind));
        }
        if self.header.uses_zbic_compression {
            return Err(NsoError::UnsupportedZbicCompression);
        }
        let expected = segment.memory_size;
        if u64::try_from(output.len()).map_err(|_| NsoError::OutputSizeMismatch {
            expected,
            actual: output.len(),
        })? != expected {
            return Err(NsoError::OutputSizeMismatch {
                expected,
                actual: output.len(),
            });
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }

        let result = decode_lz4_segment(
            self.source,
            self.source_len,
            segment.file_offset,
            segment.stored_size,
            output,
        );
        if let Err(error) = result {
            output.fill(0);
            return Err(error);
        }

        if segment.hash_checked {
            let mut hasher = Sha256::new();
            hasher.update(output);
            if hasher.finalize() != segment.sha256 {
                output.fill(0);
                return Err(NsoError::HashMismatch(kind));
            }
        }

        if !self.source.is_stable() || self.source.len() != self.source_len {
            output.fill(0);
            return Err(NsoError::SourceChanged);
        }
        Ok(output.len())
    }

    /// Checks every hash whose NSO header requests verification.
    ///
    /// Uncompressed segments are hashed in bounded chunks. Compressed segments
    /// are handled by decompress_lz4_segment_into, which verifies their hashes
    /// after decoding and before reporting success.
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

    /// Decompresses one LZ4-compressed segment within an explicit caller budget.
    ///
    /// Compressed bytes are consumed through a fixed 4 KiB input buffer. The
    /// output allocation is reserved only after the declared segment size has
    /// been checked against max_output_bytes. If the NSO header requests a
    /// SHA-256 check, the digest is verified before output is returned.
    ///
    /// ZBIC/Zstandard-compressed NSOs are rejected and require a separate
    /// decoder. This method does not map the result into guest memory.
    pub fn decompress_lz4_segment(
        &self,
        kind: NsoSegmentKind,
        max_output_bytes: u64,
    ) -> Result<Vec<u8>, NsoError> {
        let segment = *self.segment(kind);
        if !segment.compressed {
            return Err(NsoError::SegmentNotCompressed(kind));
        }
        if self.header.uses_zbic_compression {
            return Err(NsoError::UnsupportedZbicCompression(kind));
        }
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }
        if segment.memory_size > max_output_bytes
            || segment.memory_size > NSO_MAX_DECOMPRESSED_SEGMENT_SIZE
        {
            return Err(NsoError::OutputLimitExceeded(kind));
        }

        // LZ4 block compression is bounded by n + n/255 + 16 bytes.
        // Reject a huge stored extent before decoding or allocating output.
        let compressed_bound = segment
            .memory_size
            .checked_add(segment.memory_size / 255)
            .and_then(|size| size.checked_add(16))
            .ok_or(NsoError::InvalidLz4Block(kind))?;
        if segment.stored_size > compressed_bound {
            return Err(NsoError::InvalidLz4Block(kind));
        }

        let expected_output_len = usize::try_from(segment.memory_size)
            .map_err(|_| NsoError::OutputLimitExceeded(kind))?;
        let mut output = Vec::new();
        output
            .try_reserve_exact(expected_output_len)
            .map_err(|_| NsoError::AllocationFailure)?;

        let mut cursor = NsoLz4Cursor::new(
            self.source,
            self.source_len,
            segment.file_offset,
            segment.stored_size,
            kind,
        );
        let mut last_match_start: Option<usize> = None;
        let final_literal_count;

        loop {
            let token = cursor.read_byte()?;
            let literal_length = read_lz4_length(&mut cursor, token >> 4, 0, kind)?;
            let literal_end = output
                .len()
                .checked_add(literal_length)
                .ok_or(NsoError::InvalidLz4Block(kind))?;
            if literal_end > expected_output_len {
                return Err(NsoError::InvalidLz4Block(kind));
            }
            let literal_start = output.len();
            output.resize(literal_end, 0);
            cursor.read_exact(&mut output[literal_start..literal_end])?;

            // A final LZ4 sequence ends immediately after its literal run.
            // The low token nibble is unused for this final sequence.
            if cursor.remaining() == 0 {
                final_literal_count = literal_length;
                break;
            }

            let offset_low = u16::from(cursor.read_byte()?);
            let offset_high = u16::from(cursor.read_byte()?);
            let offset = offset_low | (offset_high << 8);
            if offset == 0 || usize::from(offset) > output.len() {
                return Err(NsoError::InvalidLz4Offset(kind));
            }

            let match_length = read_lz4_length(&mut cursor, token & 0x0f, 4, kind)?;
            let match_end = output
                .len()
                .checked_add(match_length)
                .ok_or(NsoError::InvalidLz4Block(kind))?;
            if match_end > expected_output_len {
                return Err(NsoError::InvalidLz4Block(kind));
            }

            last_match_start = Some(output.len());

            // Bytewise copy handles overlapping LZ4 back-references, such as
            // offset=1 repeating the previous output byte.
            while output.len() < match_end {
                let source_index = output.len() - usize::from(offset);
                let value = output[source_index];
                output.push(value);
            }
        }

        if output.len() != expected_output_len {
            return Err(NsoError::DecompressedSizeMismatch(kind));
        }

        // The LZ4 block format requires a five-byte final literal sequence and
        // the final match to begin at least 12 output bytes before block end.
        // Literal-only blocks are valid and do not contain a final match.
        if let Some(match_start) = last_match_start {
            if final_literal_count < 5
                || expected_output_len.saturating_sub(match_start) < 12
            {
                return Err(NsoError::InvalidLz4Block(kind));
            }
        }

        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }

        if segment.hash_checked {
            let mut hasher = Sha256::new();
            hasher.update(&output);
            if hasher.finalize() != segment.sha256 {
                return Err(NsoError::HashMismatch(kind));
            }
        }

        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(NsoError::SourceChanged);
        }
        Ok(output)
    }

}

/// Buffered random-access cursor over one compressed NSO segment.
struct NsoInputCursor<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    start: u64,
    length: u64,
    position: u64,
    cached_at: u64,
    cached_len: usize,
    cache: [u8; 4096],
}

impl<'a> NsoInputCursor<'a> {
    fn new(source: &'a dyn ReadAt, source_len: u64, start: u64, length: u64) -> Self {
        Self {
            source,
            source_len,
            start,
            length,
            position: 0,
            cached_at: u64::MAX,
            cached_len: 0,
            cache: [0; 4096],
        }
    }

    fn refill(&mut self) -> Result<(), NsoError> {
        if self.position >= self.length {
            return Err(NsoError::InvalidLz4Block);
        }
        let amount = usize::try_from((self.length - self.position).min(self.cache.len() as u64))
            .map_err(|_| NsoError::SegmentReadFailed)?;
        let absolute = self.start.checked_add(self.position).ok_or(NsoError::SegmentReadFailed)?;
        self.source
            .read_exact_at(absolute, &mut self.cache[..amount], self.source_len)
            .map_err(|error| match error {
                SourceReadError::SourceChanged => NsoError::SourceChanged,
                _ => NsoError::SegmentReadFailed,
            })?;
        self.cached_at = self.position;
        self.cached_len = amount;
        Ok(())
    }

    fn read_byte(&mut self) -> Result<u8, NsoError> {
        if self.position >= self.length {
            return Err(NsoError::InvalidLz4Block);
        }
        if self.cached_at == u64::MAX
            || self.position < self.cached_at
            || self.position >= self.cached_at + self.cached_len as u64
        {
            self.refill()?;
        }
        let index = usize::try_from(self.position - self.cached_at)
            .map_err(|_| NsoError::SegmentReadFailed)?;
        let value = self.cache[index];
        self.position += 1;
        Ok(value)
    }

    fn read_exact(&mut self, output: &mut [u8]) -> Result<(), NsoError> {
        let requested = u64::try_from(output.len()).map_err(|_| NsoError::InvalidLz4Block)?;
        if requested > self.length.saturating_sub(self.position) {
            return Err(NsoError::InvalidLz4Block);
        }
        let mut written = 0usize;
        while written < output.len() {
            if self.cached_at == u64::MAX
                || self.position < self.cached_at
                || self.position >= self.cached_at + self.cached_len as u64
            {
                self.refill()?;
            }
            let cache_index = usize::try_from(self.position - self.cached_at)
                .map_err(|_| NsoError::SegmentReadFailed)?;
            let available = self.cached_len - cache_index;
            let amount = available.min(output.len() - written);
            output[written..written + amount]
                .copy_from_slice(&self.cache[cache_index..cache_index + amount]);
            written += amount;
            self.position += amount as u64;
        }
        Ok(())
    }

    fn read_length(&mut self, nibble: u8) -> Result<usize, NsoError> {
        let mut length = usize::from(nibble);
        if nibble == 15 {
            loop {
                let extension = usize::from(self.read_byte()?);
                length = length.checked_add(extension).ok_or(NsoError::InvalidLz4Block)?;
                if extension != 255 {
                    break;
                }
            }
        }
        Ok(length)
    }
}

/// Decodes a raw LZ4 block into an exactly-sized caller-owned output buffer.
fn decode_lz4_segment(
    source: &dyn ReadAt,
    source_len: u64,
    input_start: u64,
    input_len: u64,
    output: &mut [u8],
) -> Result<(), NsoError> {
    if input_len == 0 {
        return if output.is_empty() { Ok(()) } else { Err(NsoError::InvalidLz4Block) };
    }

    let mut input = NsoInputCursor::new(source, source_len, input_start, input_len);
    let mut produced = 0usize;

    while input.position < input.length {
        let token = input.read_byte()?;
        let literal_len = input.read_length(token >> 4)?;
        let literal_end = produced.checked_add(literal_len).ok_or(NsoError::InvalidLz4Block)?;
        if literal_end > output.len() {
            return Err(NsoError::DecompressedSizeMismatch {
                expected: output.len() as u64,
                actual: literal_end,
            });
        }
        input.read_exact(&mut output[produced..literal_end])?;
        produced = literal_end;

        // The final LZ4 sequence contains literals only and ends exactly at EOF.
        if input.position == input.length {
            break;
        }

        let offset_low = usize::from(input.read_byte()?);
        let offset_high = usize::from(input.read_byte()?);
        let offset = offset_low | (offset_high << 8);
        if offset == 0 || offset > produced {
            return Err(NsoError::InvalidLz4Offset);
        }

        let match_len = input
            .read_length(token & 0x0f)?
            .checked_add(4)
            .ok_or(NsoError::InvalidLz4Block)?;
        let match_end = produced.checked_add(match_len).ok_or(NsoError::InvalidLz4Block)?;
        if match_end > output.len() {
            return Err(NsoError::DecompressedSizeMismatch {
                expected: output.len() as u64,
                actual: match_end,
            });
        }

        // Byte-wise copying is intentional: LZ4 matches may overlap their source.
        for index in produced..match_end {
            output[index] = output[index - offset];
        }
        produced = match_end;
    }

    if produced != output.len() {
        return Err(NsoError::DecompressedSizeMismatch {
            expected: output.len() as u64,
            actual: produced,
        });
    }
    if !source.is_stable() || source.len() != source_len {
        return Err(NsoError::SourceChanged);
    }
    Ok(())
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
        && NSO_MAX_DECOMPRESSED_SEGMENT_SIZE == 256 * 1024 * 1024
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
        put32(&mut bytes, 0x0c, 0x38);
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


    fn compressed_fixture(block: &[u8], plaintext: &[u8], flags: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; NSO_HEADER_SIZE + block.len()];
        let empty_segment_offset = bytes.len() as u32;
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, FLAG_TEXT_COMPRESSED | flags);
        put32(&mut bytes, 0x10, NSO_HEADER_SIZE as u32);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, plaintext.len() as u32);
        put32(&mut bytes, 0x20, empty_segment_offset);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, 0);
        put32(&mut bytes, 0x30, empty_segment_offset);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, 0);
        put32(&mut bytes, 0x3c, 0);
        put32(&mut bytes, 0x60, block.len() as u32);
        bytes[NSO_HEADER_SIZE..].copy_from_slice(block);
        if flags & FLAG_TEXT_HASH != 0 {
            bytes[0xa0..0xc0].copy_from_slice(&crate::sha256::digest(plaintext));
        }
        bytes
    }

    #[test]
    fn decompresses_literal_only_lz4_block_and_checks_declared_sha256() {
        let plain = b"TEXT";
        let block = [0x40, b'T', b'E', b'X', b'T'];
        let bytes = compressed_fixture(&block, plain, FLAG_TEXT_HASH);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 4).unwrap(),
            plain
        );
    }

    #[test]
    fn decompresses_overlapping_back_reference_with_required_literal_tail() {
        let plain = b"AAAAAAAAA12345";
        let block = [0x14, b'A', 0x01, 0x00, 0x50, b'1', b'2', b'3', b'4', b'5'];
        let bytes = compressed_fixture(&block, plain, FLAG_TEXT_HASH);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).unwrap(),
            plain
        );
    }

    #[test]
    fn supports_extended_literal_and_match_lengths() {
        let literal_plain = b"abcdefghijklmnopq";
        let mut literal_block = vec![0xf0, 2];
        literal_block.extend_from_slice(literal_plain);
        let literal_bytes = compressed_fixture(&literal_block, literal_plain, FLAG_TEXT_HASH);
        let literal_source = SliceSource::new(&literal_bytes);
        let literal_archive = NsoArchive::parse(&literal_source).unwrap();
        assert_eq!(
            literal_archive.decompress_lz4_segment(NsoSegmentKind::Text, 32).unwrap(),
            literal_plain
        );

        let match_plain = b"AAAAAAAAAAAAAAAAAAAAA12345";
        let match_block = [
            0x1f, 1, b'A', 0x01, 0x00, 0x50, b'1', b'2', b'3', b'4', b'5',
        ];
        let match_bytes = compressed_fixture(&match_block, match_plain, FLAG_TEXT_HASH);
        let match_source = SliceSource::new(&match_bytes);
        let match_archive = NsoArchive::parse(&match_source).unwrap();
        assert_eq!(
            match_archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).unwrap(),
            match_plain
        );
    }

    #[test]
    fn streams_lz4_input_across_fixed_buffer_boundaries() {
        let plain = vec![b'Q'; 5000];
        let mut block = vec![0xf0];
        let mut remaining = plain.len() - 15;
        while remaining >= 255 {
            block.push(0xff);
            remaining -= 255;
        }
        block.push(remaining as u8);
        block.extend_from_slice(&plain);

        let bytes = compressed_fixture(&block, &plain, FLAG_TEXT_HASH);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(
                NsoSegmentKind::Text,
                NSO_MAX_DECOMPRESSED_SEGMENT_SIZE
            ).unwrap(),
            plain
        );
    }

    #[test]
    fn enforces_absolute_temporary_output_ceiling() {
        let block = [0x40, b'T', b'E', b'X', b'T'];
        let mut bytes = compressed_fixture(&block, b"TEXT", 0);
        put32(
            &mut bytes,
            0x18,
            (NSO_MAX_DECOMPRESSED_SEGMENT_SIZE + 1) as u32,
        );
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, u64::MAX).err(),
            Some(NsoError::OutputLimitExceeded(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn rejects_invalid_lz4_offsets_truncation_and_expansion() {
        let plain = b"AAAAAAAAA12345";
        let zero_offset = [0x10, b'A', 0x00, 0x00, 0x50, b'1', b'2', b'3', b'4', b'5'];
        let bytes = compressed_fixture(&zero_offset, plain, 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).err(),
            Some(NsoError::InvalidLz4Offset(NsoSegmentKind::Text))
        );

        let too_far_offset = [0x10, b'A', 0x02, 0x00, 0x50, b'1', b'2', b'3', b'4', b'5'];
        let bytes = compressed_fixture(&too_far_offset, plain, 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).err(),
            Some(NsoError::InvalidLz4Offset(NsoSegmentKind::Text))
        );

        let truncated_length = [0xf0];
        let bytes = compressed_fixture(&truncated_length, plain, 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).err(),
            Some(NsoError::InvalidLz4Block(NsoSegmentKind::Text))
        );

        let truncated_literals = [0x50, b'a', b'b'];
        let bytes = compressed_fixture(&truncated_literals, b"abcde", 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 64).err(),
            Some(NsoError::InvalidLz4Block(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn rejects_lz4_input_beyond_compress_bound_before_decode() {
        let block = [0x40, b'T', b'E', b'X', b'T'];
        let mut bytes = compressed_fixture(&block, b"TEXT", 0);
        bytes.extend_from_slice(&[0u8; 32]);
        put32(&mut bytes, 0x60, (block.len() + 32) as u32);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 16).err(),
            Some(NsoError::InvalidLz4Block(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn enforces_output_budget_declared_size_and_hash() {
        let plain = b"TEXT";
        let block = [0x40, b'T', b'E', b'X', b'T'];
        let bytes = compressed_fixture(&block, plain, FLAG_TEXT_HASH);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 3).err(),
            Some(NsoError::OutputLimitExceeded(NsoSegmentKind::Text))
        );

        let mut corrupt_size = bytes.clone();
        put32(&mut corrupt_size, 0x18, 5);
        let source = SliceSource::new(&corrupt_size);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 16).err(),
            Some(NsoError::DecompressedSizeMismatch(NsoSegmentKind::Text))
        );

        let mut bad_hash = bytes;
        bad_hash[0xa0] = 0xff;
        let source = SliceSource::new(&bad_hash);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 16).err(),
            Some(NsoError::HashMismatch(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn refuses_uncompressed_and_zbic_segments_in_lz4_decoder() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 16).err(),
            Some(NsoError::SegmentNotCompressed(NsoSegmentKind::Text))
        );

        let block = [0x40, b'T', b'E', b'X', b'T'];
        let bytes = compressed_fixture(&block, b"TEXT", FLAG_ZBIC_COMPRESSION);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment(NsoSegmentKind::Text, 16).err(),
            Some(NsoError::UnsupportedZbicCompression(NsoSegmentKind::Text))
        );
    }

    #[test]
    fn parses_header_and_exposes_bounded_uncompressed_segments() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(archive.header().flags, 0x38);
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
        put32(&mut bytes, 0x0c, 0x38 | FLAG_TEXT_COMPRESSED);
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

    fn compressed_text_fixture(block: &[u8], decoded: &[u8], hash_checked: bool) -> Vec<u8> {
        let mut bytes = fixture();
        let text_offset = 0x100usize;
        bytes.truncate(text_offset);
        bytes.extend_from_slice(block);
        let rodata_offset = text_offset + block.len();
        let data_offset = rodata_offset + 4;
        bytes.extend_from_slice(b"RODT");
        bytes.extend_from_slice(b"DATA");
        put32(&mut bytes, 0x10, text_offset as u32);
        put32(&mut bytes, 0x18, decoded.len() as u32);
        put32(&mut bytes, 0x20, rodata_offset as u32);
        put32(&mut bytes, 0x30, data_offset as u32);
        put32(&mut bytes, 0x60, block.len() as u32);
        let flags = FLAG_TEXT_COMPRESSED | if hash_checked { FLAG_TEXT_HASH } else { 0 };
        put32(&mut bytes, 0x0c, flags);
        if hash_checked {
            let digest = crate::sha256::digest(decoded);
            bytes[0xa0..0xc0].copy_from_slice(&digest);
        }
        bytes
    }

    #[test]
    fn decompresses_lz4_literal_only_text_and_verifies_uncompressed_hash() {
        let block = [0x80, b'T', b'E', b'X', b'T', b'D', b'A', b'T', b'A'];
        let decoded = *b"TEXTDATA";
        let bytes = compressed_text_fixture(&block, &decoded, true);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0u8; 8];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Ok(8)
        );
        assert_eq!(&output, b"TEXTDATA");
    }

    #[test]
    fn decodes_lz4_literal_run_across_input_cache_boundaries() {
        let literal_len = 5000usize;
        let mut block = vec![0xf0];
        let mut remaining = literal_len - 15;
        while remaining >= 255 {
            block.push(255);
            remaining -= 255;
        }
        block.push(remaining as u8);
        let decoded: Vec<u8> = (0..literal_len).map(|index| (index % 251) as u8).collect();
        block.extend_from_slice(&decoded);

        let bytes = compressed_text_fixture(&block, &decoded, false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = vec![0; literal_len];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Ok(literal_len)
        );
        assert_eq!(output, decoded);
    }

    #[test]
    fn decompresses_lz4_overlapping_back_references() {
        let block = [
            0x35, b'a', b'b', b'c', 0x03, 0x00,
            0xb0, b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'0', b'!',
        ];
        let mut decoded = Vec::from(&b"abcabcabcabc"[..]);
        decoded.extend_from_slice(b"1234567890!");
        let bytes = compressed_text_fixture(&block, &decoded, false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = vec![0u8; decoded.len()];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Ok(decoded.len())
        );
        assert_eq!(output, decoded);
    }

    #[test]
    fn rejects_lz4_invalid_offsets_truncation_and_size_mismatch() {
        let invalid_offset = [0x10, b'a', 0x00, 0x00, 0x00];
        let bytes = compressed_text_fixture(&invalid_offset, b"aaaaa", false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0xaa; 5];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::InvalidLz4Offset)
        );
        assert_eq!(output, [0; 5]);

        let truncated = [0xf0, 0xff];
        let bytes = compressed_text_fixture(&truncated, b"1234567890123456", false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0xaa; 16];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::InvalidLz4Block)
        );
        assert_eq!(output, [0; 16]);
    }

    #[test]
    fn refuses_wrong_output_size_uncompressed_and_zbic_segments() {
        let literal = [0x40, b'T', b'E', b'S', b'T'];
        let bytes = compressed_text_fixture(&literal, b"TEST", false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0u8; 3];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::OutputSizeMismatch { expected: 4, actual: 3 })
        );

        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0u8; 4];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::SegmentNotCompressed(NsoSegmentKind::Text))
        );

        let mut bytes = compressed_text_fixture(&literal, b"TEST", false);
        put32(&mut bytes, 0x0c, FLAG_TEXT_COMPRESSED | FLAG_ZBIC_COMPRESSION);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::UnsupportedZbicCompression)
        );
    }

    #[test]
    fn clears_decompressed_segment_when_declared_hash_mismatches() {
        let block = [0x40, b'T', b'E', b'S', b'T'];
        let mut bytes = compressed_text_fixture(&block, b"FAIL", true);
        bytes[0xa0..0xc0].copy_from_slice(&crate::sha256::digest(b"NOPE"));
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut output = [0xaa; 4];
        assert_eq!(
            archive.decompress_lz4_segment_into(NsoSegmentKind::Text, &mut output),
            Err(NsoError::HashMismatch(NsoSegmentKind::Text))
        );
        assert_eq!(output, [0; 4]);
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
        bytes.extend_from_slice(b"mod\0");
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
