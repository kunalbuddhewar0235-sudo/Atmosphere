//! Bounded XCI CardHeader, root-partition and secure-HFS0 inspection.
//!
//! This validates structural metadata and declared SHA-256 prefixes only. It
//! does not verify the retail RSA card-header signature or decrypt NCAs.

use super::hfs0::{Hfs0Archive, Hfs0Entry, Hfs0Error};
use super::{ReadAt, SourceReadError};
use crate::sha256::Sha256;

pub const CARD_HEADER_OFFSET: u64 = 0x1000;
pub const CARD_HEADER_SIZE: usize = 0x200;
pub const EXPECTED_ROOT_HFS0_OFFSET: u64 = 0x10000;
pub const GAMECARD_PAGE_SIZE: u64 = 0x200;
pub const MAXIMUM_ROOT_HEADER_SIZE: u64 = 16 * 1024 * 1024;
pub const MAXIMUM_AGGREGATE_ROOT_HASH_BYTES: u64 = 64 * 1024 * 1024;
pub const MAXIMUM_AGGREGATE_SECURE_HASH_BYTES: u64 = 64 * 1024 * 1024;
const ROOT_PARTITIONS: [&str; 4] = ["normal", "logo", "update", "secure"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XciError {
    SourceChanged,
    HeaderTooSmall,
    CardHeaderReadFailed,
    InvalidCardHeaderMagic,
    UnsupportedPartitionOffset,
    InvalidPartitionHeaderSize,
    PartitionHeaderOutOfBounds,
    RootHfs0ParseFailed,
    RootHeaderSizeMismatch,
    RootHeaderHashReadFailed,
    RootHeaderHashMismatch,
    InvalidRootPartitionSet,
    SecurePartitionMissing,
    RootPartitionHashFailed,
    SecurePartitionParseFailed,
    SecureEntryHashFailed,
    SecureHashBudgetExceeded,
    AllocationFailure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XciPartitionInfo {
    pub name: String,
    pub offset: u64,
    pub size: u64,
    pub hashed_size: u32,
    pub hash: [u8; 32],
}

impl From<&Hfs0Entry> for XciPartitionInfo {
    fn from(entry: &Hfs0Entry) -> Self {
        Self {
            name: entry.name.clone(),
            offset: entry.offset,
            size: entry.size,
            hashed_size: entry.hashed_size,
            hash: entry.hash,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XciContentEntry {
    pub name: String,
    /// Absolute byte offset from the beginning of the XCI source.
    pub absolute_offset: u64,
    pub size: u64,
    pub hashed_size: u32,
    pub hash: [u8; 32],
}

impl XciContentEntry {
    pub fn is_nca(&self) -> bool {
        self.name.ends_with(".nca")
    }
}

/// Parsed XCI metadata. The source must outlive this value and remain stable.
/// Content entries expose bounded random-access views; the XCI is never loaded
/// as a single allocation.
pub struct XciInspection<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    pub package_id: [u8; 8],
    pub root_hfs0_offset: u64,
    pub root_header_size: u64,
    pub root_header_hash_verified: bool,
    pub root_partition_hashes_verified: usize,
    pub root_partition_hash_bytes_verified: u64,
    pub secure_entry_hashes_verified: usize,
    pub secure_hash_bytes_verified: u64,
    pub root_partitions: Vec<XciPartitionInfo>,
    pub secure_entries: Vec<XciContentEntry>,
}

impl<'a> XciInspection<'a> {
    pub fn secure_nca_count(&self) -> usize {
        self.secure_entries.iter().filter(|entry| entry.is_nca()).count()
    }

    pub fn content_source<'b>(
        &'b self,
        entry_name: &str,
    ) -> Result<XciContentSource<'a>, XciError> {
        if !self.source.is_stable() || self.source.len() != self.source_len {
            return Err(XciError::SourceChanged);
        }
        let entry = self.secure_entries.iter()
            .find(|entry| entry.name == entry_name)
            .ok_or(XciError::SecurePartitionParseFailed)?;
        if entry.absolute_offset > self.source_len
            || entry.size > self.source_len - entry.absolute_offset
        {
            return Err(XciError::PartitionHeaderOutOfBounds);
        }
        Ok(XciContentSource {
            source: self.source,
            source_len: self.source_len,
            absolute_offset: entry.absolute_offset,
            size: entry.size,
        })
    }
}

/// A bounded view of one file within the XCI secure partition.
#[derive(Clone, Copy)]
pub struct XciContentSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    absolute_offset: u64,
    size: u64,
}

impl ReadAt for XciContentSource<'_> {
    fn len(&self) -> u64 {
        if self.is_stable() { self.size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.size || requested > self.size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.absolute_offset.checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source_len)
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.size {
            return Err(SourceReadError::SourceChanged);
        }
        self.read_at(offset, output)
    }
}

struct RangeSource<'a> {
    parent: &'a dyn ReadAt,
    parent_len: u64,
    offset: u64,
    size: u64,
}

impl<'a> RangeSource<'a> {
    fn new(
        parent: &'a dyn ReadAt,
        offset: u64,
        size: u64,
    ) -> Result<Self, XciError> {
        let parent_len = parent.len();
        if !parent.is_stable() {
            return Err(XciError::SourceChanged);
        }
        if offset > parent_len || size > parent_len - offset {
            return Err(XciError::PartitionHeaderOutOfBounds);
        }
        Ok(Self { parent, parent_len, offset, size })
    }
}

impl ReadAt for RangeSource<'_> {
    fn len(&self) -> u64 {
        if self.is_stable() { self.size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.parent.is_stable() && self.parent.len() == self.parent_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.size || requested > self.size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.offset.checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.parent.read_exact_at(absolute, output, self.parent_len)
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.size {
            return Err(SourceReadError::SourceChanged);
        }
        self.read_at(offset, output)
    }
}

pub struct XciReader;

impl XciReader {
    pub fn parse<'a>(source: &'a dyn ReadAt) -> Result<XciInspection<'a>, XciError> {
        if !source.is_stable() {
            return Err(XciError::SourceChanged);
        }
        let source_len = source.len();
        const TRIMMED_CARD_HEADER_OFFSET: u64 = 0x0000;
        const TRIMMED_ROOT_HFS0_OFFSET: u64 = 0xF000;
        let standard_end = CARD_HEADER_OFFSET
            .checked_add(CARD_HEADER_SIZE as u64)
            .ok_or(XciError::HeaderTooSmall)?;
        let trimmed_end = CARD_HEADER_SIZE as u64;
        if source_len < trimmed_end {
            return Err(XciError::HeaderTooSmall);
        }

        let mut card_header = [0u8; CARD_HEADER_SIZE];
        let mut is_trimmed = false;
        if source_len >= standard_end {
            source.read_exact_at(CARD_HEADER_OFFSET, &mut card_header, source_len)
                .map_err(|error| match error {
                    SourceReadError::SourceChanged => XciError::SourceChanged,
                    SourceReadError::OutOfBounds | SourceReadError::ReadFailed =>
                        XciError::CardHeaderReadFailed,
                })?;
        }
        if source_len < standard_end || &card_header[0x100..0x104] != b"HEAD" {
            source.read_exact_at(TRIMMED_CARD_HEADER_OFFSET, &mut card_header, source_len)
                .map_err(|error| match error {
                    SourceReadError::SourceChanged => XciError::SourceChanged,
                    SourceReadError::OutOfBounds | SourceReadError::ReadFailed =>
                        XciError::CardHeaderReadFailed,
                })?;
            if &card_header[0x100..0x104] != b"HEAD" {
                return Err(XciError::InvalidCardHeaderMagic);
            }
            is_trimmed = true;
        }

        let raw_root_address = read_u64_le(&card_header[0x130..0x138]);
        let header_size = read_u64_le(&card_header[0x138..0x140]);
        if header_size == 0 || header_size > MAXIMUM_ROOT_HEADER_SIZE {
            return Err(XciError::InvalidPartitionHeaderSize);
        }
        let header_end = if is_trimmed {
            CARD_HEADER_SIZE as u64
        } else {
            standard_end
        };
        let key_area_bias = if is_trimmed { 0u64 } else { CARD_HEADER_OFFSET };
        // Retail CardHeader.partition_fs_header_address (0x130) is stored in bytes
        // (commonly 0xF000 relative to CardHeader, placing root HFS0 at 0x10000 in
        // untrimmed dumps and 0xF000 in trimmed dumps, or 0x10000 as a file offset).
        // Also accept 0x200-byte page units used by earlier synthetic fixtures.
        let mut candidates = [None; 5];
        candidates[0] = key_area_bias.checked_add(raw_root_address);
        candidates[1] = Some(raw_root_address);
        if is_trimmed {
            candidates[2] = raw_root_address.checked_sub(CARD_HEADER_OFFSET);
        }
        candidates[3] = raw_root_address.checked_mul(GAMECARD_PAGE_SIZE);
        if is_trimmed {
            candidates[4] = candidates[3].and_then(|value| value.checked_sub(CARD_HEADER_OFFSET));
        }
        let mut root_offset = None;
        let mut seen = [None; 5];
        let mut seen_count = 0usize;
        for candidate in candidates.into_iter().flatten() {
            if seen[..seen_count].contains(&Some(candidate)) {
                continue;
            }
            seen[seen_count] = Some(candidate);
            seen_count += 1;
            if candidate < header_end
                || candidate % GAMECARD_PAGE_SIZE != 0
                || candidate > source_len
                || header_size > source_len - candidate
            {
                continue;
            }
            let mut magic = [0u8; 4];
            if source.read_exact_at(candidate, &mut magic, source_len).is_ok()
                && &magic == b"HFS0"
            {
                root_offset = Some(candidate);
                break;
            }
        }
        let root_offset = match root_offset {
            Some(offset) => offset,
            None => {
                // Preserve PartitionHeaderOutOfBounds for legacy fixtures whose
                // offset matches a standard slot but extends past EOF.
                if raw_root_address == EXPECTED_ROOT_HFS0_OFFSET / GAMECARD_PAGE_SIZE
                    || raw_root_address == TRIMMED_ROOT_HFS0_OFFSET
                    || raw_root_address == EXPECTED_ROOT_HFS0_OFFSET
                {
                    let fallback = if is_trimmed {
                        TRIMMED_ROOT_HFS0_OFFSET
                    } else {
                        EXPECTED_ROOT_HFS0_OFFSET
                    };
                    if fallback > source_len || header_size > source_len - fallback {
                        return Err(XciError::PartitionHeaderOutOfBounds);
                    }
                }
                return Err(XciError::UnsupportedPartitionOffset);
            }
        };

        let root_source = RangeSource::new(source, root_offset, source_len - root_offset)?;
        let root_archive = Hfs0Archive::parse(&root_source)
            .map_err(map_root_hfs0_error)?;
        if root_archive.data_region_offset() != header_size {
            return Err(XciError::RootHeaderSizeMismatch);
        }

        let calculated_root_hash = hash_prefix(&root_source, header_size)?;
        let mut expected_root_hash = [0u8; 32];
        expected_root_hash.copy_from_slice(&card_header[0x140..0x160]);
        if !constant_time_equal(&calculated_root_hash, &expected_root_hash) {
            return Err(XciError::RootHeaderHashMismatch);
        }

        if root_archive.entries().is_empty() || root_archive.entries().len() > ROOT_PARTITIONS.len() {
            return Err(XciError::InvalidRootPartitionSet);
        }
        for entry in root_archive.entries() {
            if !ROOT_PARTITIONS.contains(&entry.name.as_str()) {
                return Err(XciError::InvalidRootPartitionSet);
            }
        }

        let secure_partition = root_archive.find_entry("secure")
            .ok_or(XciError::SecurePartitionMissing)?;
        let secure_partition_offset = root_archive.data_region_offset()
            .checked_add(secure_partition.offset)
            .ok_or(XciError::PartitionHeaderOutOfBounds)?;
        let secure_partition_view = root_archive.entry_source("secure")
            .map_err(map_root_hfs0_error)?;

        let mut root_hash_count = 0usize;
        let mut root_hash_bytes = 0u64;
        for entry in root_archive.entries() {
            if root_hash_bytes > MAXIMUM_AGGREGATE_ROOT_HASH_BYTES
                || u64::from(entry.hashed_size) >
                    MAXIMUM_AGGREGATE_ROOT_HASH_BYTES - root_hash_bytes
            {
                return Err(XciError::SecureHashBudgetExceeded);
            }
            let hashed = root_archive.verify_entry_hash(&entry.name, super::hfs0::DEFAULT_CHUNK_BYTES)
                .map_err(|error| map_hash_error(error, XciError::RootPartitionHashFailed))?;
            root_hash_count += 1;
            root_hash_bytes = root_hash_bytes.checked_add(hashed)
                .ok_or(XciError::SecureHashBudgetExceeded)?;
        }

        let secure_archive = Hfs0Archive::parse(&secure_partition_view)
            .map_err(|_| XciError::SecurePartitionParseFailed)?;

        let mut secure_hash_count = 0usize;
        let mut secure_hash_bytes = 0u64;
        let mut secure_entries = Vec::new();
        secure_entries.try_reserve_exact(secure_archive.entries().len())
            .map_err(|_| XciError::AllocationFailure)?;

        for entry in secure_archive.entries() {
            if secure_hash_bytes > MAXIMUM_AGGREGATE_SECURE_HASH_BYTES
                || u64::from(entry.hashed_size) >
                    MAXIMUM_AGGREGATE_SECURE_HASH_BYTES - secure_hash_bytes
            {
                return Err(XciError::SecureHashBudgetExceeded);
            }
            let hashed = secure_archive.verify_entry_hash(&entry.name, super::hfs0::DEFAULT_CHUNK_BYTES)
                .map_err(|error| map_hash_error(error, XciError::SecureEntryHashFailed))?;
            secure_hash_count += 1;
            secure_hash_bytes = secure_hash_bytes.checked_add(hashed)
                .ok_or(XciError::SecureHashBudgetExceeded)?;

            let absolute_offset = root_offset
                .checked_add(secure_partition_offset)
                .and_then(|value| value.checked_add(secure_archive.data_region_offset()))
                .and_then(|value| value.checked_add(entry.offset))
                .ok_or(XciError::PartitionHeaderOutOfBounds)?;
            if absolute_offset > source_len || entry.size > source_len - absolute_offset {
                return Err(XciError::PartitionHeaderOutOfBounds);
            }
            secure_entries.push(XciContentEntry {
                name: entry.name.clone(),
                absolute_offset,
                size: entry.size,
                hashed_size: entry.hashed_size,
                hash: entry.hash,
            });
        }

        if !source.is_stable() || source.len() != source_len {
            return Err(XciError::SourceChanged);
        }

        let package_id = card_header[0x110..0x118]
            .try_into()
            .expect("fixed-size package identifier");
        Ok(XciInspection {
            source,
            source_len,
            package_id,
            root_hfs0_offset: root_offset,
            root_header_size: header_size,
            root_header_hash_verified: true,
            root_partition_hashes_verified: root_hash_count,
            root_partition_hash_bytes_verified: root_hash_bytes,
            secure_entry_hashes_verified: secure_hash_count,
            secure_hash_bytes_verified: secure_hash_bytes,
            root_partitions: root_archive.entries().iter().map(XciPartitionInfo::from).collect(),
            secure_entries,
        })
    }
}

fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("eight-byte little-endian value"))
}

fn constant_time_equal(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    let mut difference = 0u8;
    for index in 0..32 {
        difference |= lhs[index] ^ rhs[index];
    }
    difference == 0
}

fn hash_prefix(source: &dyn ReadAt, size: u64) -> Result<[u8; 32], XciError> {
    if size > source.len() || !source.is_stable() {
        return Err(XciError::SourceChanged);
    }
    let chunk_bytes = super::hfs0::DEFAULT_CHUNK_BYTES;
    let first_len = usize::try_from(size.min(chunk_bytes as u64))
        .map_err(|_| XciError::AllocationFailure)?;
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(first_len).map_err(|_| XciError::AllocationFailure)?;
    buffer.resize(first_len, 0);

    let mut hasher = Sha256::new();
    let mut consumed = 0u64;
    while consumed < size {
        let amount = usize::try_from((size - consumed).min(chunk_bytes as u64))
            .map_err(|_| XciError::AllocationFailure)?;
        source.read_exact_at(consumed, &mut buffer[..amount], source.len())
            .map_err(|error| match error {
                SourceReadError::SourceChanged => XciError::SourceChanged,
                SourceReadError::OutOfBounds | SourceReadError::ReadFailed =>
                    XciError::RootHeaderHashReadFailed,
            })?;
        hasher.update(&buffer[..amount]);
        consumed += amount as u64;
    }
    if !source.is_stable() {
        return Err(XciError::SourceChanged);
    }
    Ok(hasher.finalize())
}

fn map_root_hfs0_error(error: Hfs0Error) -> XciError {
    match error {
        Hfs0Error::SourceChanged => XciError::SourceChanged,
        Hfs0Error::AllocationFailure => XciError::AllocationFailure,
        _ => XciError::RootHfs0ParseFailed,
    }
}

fn map_hash_error(error: Hfs0Error, fallback: XciError) -> XciError {
    match error {
        Hfs0Error::SourceChanged => XciError::SourceChanged,
        Hfs0Error::AllocationFailure => XciError::AllocationFailure,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{package::SliceSource, sha256::digest};

    fn make_hfs0(entries: &[(&str, &[u8], usize)]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut table = Vec::new();
        let mut data = Vec::new();
        for (name, bytes, hashed_size) in entries {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
            table.extend_from_slice(&(data.len() as u64).to_le_bytes());
            table.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            table.extend_from_slice(&name_offset.to_le_bytes());
            table.extend_from_slice(&(*hashed_size as u32).to_le_bytes());
            table.extend_from_slice(&[0u8; 8]);
            table.extend_from_slice(&digest(&bytes[..*hashed_size]));
            data.extend_from_slice(bytes);
        }
        let mut archive = Vec::new();
        archive.extend_from_slice(b"HFS0");
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        archive.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        archive.extend_from_slice(&table);
        archive.extend_from_slice(&strings);
        archive.extend_from_slice(&data);
        archive
    }

    fn make_xci(secure_partition: &[u8]) -> Vec<u8> {
        let root = make_hfs0(&[("secure", secure_partition, secure_partition.len())]);
        let root_header_size = (16 + 64 + "secure".len() + 1) as u64;
        let root_hash = digest(&root[..root_header_size as usize]);
        let mut image = vec![0u8; (EXPECTED_ROOT_HFS0_OFFSET as usize) + root.len()];
        let card = &mut image[CARD_HEADER_OFFSET as usize
            ..CARD_HEADER_OFFSET as usize + CARD_HEADER_SIZE];
        card[0x100..0x104].copy_from_slice(b"HEAD");
        card[0x110..0x118].copy_from_slice(b"RUSTXCI1");
        card[0x130..0x138].copy_from_slice(
            &(EXPECTED_ROOT_HFS0_OFFSET / GAMECARD_PAGE_SIZE).to_le_bytes()
        );
        card[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
        card[0x140..0x160].copy_from_slice(&root_hash);
        image[EXPECTED_ROOT_HFS0_OFFSET as usize..].copy_from_slice(&root);
        image
    }

    #[test]
    fn inspects_xci_root_secure_partition_and_nca_entry() {
        let nca_payload = b"rust-nca-fixture";
        let secure = make_hfs0(&[("program.nca", nca_payload, nca_payload.len())]);
        let image = make_xci(&secure);
        let source = SliceSource::new(&image);
        let inspection = XciReader::parse(&source).unwrap();

        assert_eq!(&inspection.package_id, b"RUSTXCI1");
        assert!(inspection.root_header_hash_verified);
        assert_eq!(inspection.root_partitions.len(), 1);
        assert_eq!(inspection.root_partitions[0].name, "secure");
        assert_eq!(inspection.secure_nca_count(), 1);
        assert_eq!(inspection.root_partition_hashes_verified, 1);
        assert_eq!(inspection.secure_entry_hashes_verified, 1);

        let entry = inspection.secure_entries.iter().find(|entry| entry.name == "program.nca").unwrap();
        let content_source = inspection.content_source("program.nca").unwrap();
        assert_eq!(content_source.len(), nca_payload.len() as u64);
        let mut read_back = vec![0u8; nca_payload.len()];
        content_source.read_at(0, &mut read_back).unwrap();
        assert_eq!(&read_back, nca_payload);
        assert_eq!(entry.absolute_offset + entry.size, EXPECTED_ROOT_HFS0_OFFSET + image.len() as u64 - EXPECTED_ROOT_HFS0_OFFSET);
    }

    #[test]
    fn rejects_bad_card_header_and_partition_header_digest() {
        let secure = make_hfs0(&[("x.nca", b"x", 1)]);
        let mut image = make_xci(&secure);
        image[CARD_HEADER_OFFSET as usize + 0x100] = b'X';
        assert_eq!(XciReader::parse(&SliceSource::new(&image)).err(), Some(XciError::InvalidCardHeaderMagic));

        let mut image = make_xci(&secure);
        image[CARD_HEADER_OFFSET as usize + 0x140] ^= 1;
        assert_eq!(XciReader::parse(&SliceSource::new(&image)).err(), Some(XciError::RootHeaderHashMismatch));
    }

    #[test]
    fn rejects_missing_secure_partition_and_bad_partition_hash() {
        let no_secure = make_hfs0(&[("normal", b"normal", 6)]);
        let root_header_size = (16 + 64 + "normal".len() + 1) as u64;
        let root_hash = digest(&no_secure[..root_header_size as usize]);
        let mut image = vec![0u8; EXPECTED_ROOT_HFS0_OFFSET as usize + no_secure.len()];
        let card = &mut image[CARD_HEADER_OFFSET as usize..CARD_HEADER_OFFSET as usize + CARD_HEADER_SIZE];
        card[0x100..0x104].copy_from_slice(b"HEAD");
        card[0x130..0x138].copy_from_slice(&0x80u64.to_le_bytes());
        card[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
        card[0x140..0x160].copy_from_slice(&root_hash);
        image[EXPECTED_ROOT_HFS0_OFFSET as usize..].copy_from_slice(&no_secure);
        assert_eq!(XciReader::parse(&SliceSource::new(&image)).err(), Some(XciError::SecurePartitionMissing));

        let secure = make_hfs0(&[("x.nca", b"x", 1)]);
        let mut image = make_xci(&secure);
        // Corrupt the secure partition bytes after its root hash was calculated.
        let secure_start = EXPECTED_ROOT_HFS0_OFFSET as usize + (16 + 64 + "secure".len() + 1);
        image[secure_start] ^= 0x55;
        assert_eq!(XciReader::parse(&SliceSource::new(&image)).err(), Some(XciError::RootPartitionHashFailed));
    }

    #[test]
    fn rejects_truncated_and_nonstandard_root_locations() {
        assert_eq!(XciReader::parse(&SliceSource::new(b"XCI")).err(), Some(XciError::HeaderTooSmall));
        let secure = make_hfs0(&[("x.nca", b"x", 1)]);
        let mut image = make_xci(&secure);
        image[CARD_HEADER_OFFSET as usize + 0x130] = 0;
        assert_eq!(XciReader::parse(&SliceSource::new(&image)).err(), Some(XciError::UnsupportedPartitionOffset));
    }

    #[test]
    fn inspects_trimmed_xci_without_key_area_prefix() {
        let secure = make_hfs0(&[("trimmed.nca", b"trimmed-nca", 11)]);
        let root = make_hfs0(&[("secure", &secure, secure.len())]);
        let root_header_size = (16 + 64 + "secure".len() + 1) as u64;
        let root_hash = digest(&root[..root_header_size as usize]);
        let trimmed_root_offset = 0xF000usize;
        let mut image = vec![0u8; trimmed_root_offset + root.len()];
        image[0x100..0x104].copy_from_slice(b"HEAD");
        image[0x110..0x118].copy_from_slice(b"TRIMXCI1");
        image[0x130..0x138].copy_from_slice(&0x80u64.to_le_bytes());
        image[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
        image[0x140..0x160].copy_from_slice(&root_hash);
        image[trimmed_root_offset..].copy_from_slice(&root);
        let source = SliceSource::new(&image);
        let inspection = XciReader::parse(&source).unwrap();
        assert_eq!(&inspection.package_id, b"TRIMXCI1");
        assert_eq!(inspection.root_hfs0_offset, trimmed_root_offset as u64);
        assert_eq!(inspection.secure_nca_count(), 1);
    }

    #[test]
    fn inspects_retail_byte_encoded_xci_root_offsets() {
        let secure = make_hfs0(&[("retail.nca", b"retail-nca!", 11)]);
        let root = make_hfs0(&[("secure", &secure, secure.len())]);
        let root_header_size = (16 + 64 + "secure".len() + 1) as u64;
        let root_hash = digest(&root[..root_header_size as usize]);

        // Untrimmed retail XCI: CardHeader[0x130] = 0xF000 (relative to CardHeader at 0x1000 -> 0x10000).
        for raw_addr in [0xF000u64, 0x10000u64] {
            let mut image = vec![0u8; EXPECTED_ROOT_HFS0_OFFSET as usize + root.len()];
            let card = &mut image[CARD_HEADER_OFFSET as usize
                ..CARD_HEADER_OFFSET as usize + CARD_HEADER_SIZE];
            card[0x100..0x104].copy_from_slice(b"HEAD");
            card[0x110..0x118].copy_from_slice(b"RETXCI01");
            card[0x130..0x138].copy_from_slice(&raw_addr.to_le_bytes());
            card[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
            card[0x140..0x160].copy_from_slice(&root_hash);
            image[EXPECTED_ROOT_HFS0_OFFSET as usize..].copy_from_slice(&root);
            let source = SliceSource::new(&image);
            let inspection = XciReader::parse(&source).unwrap();
            assert_eq!(inspection.root_hfs0_offset, EXPECTED_ROOT_HFS0_OFFSET);
            assert_eq!(inspection.secure_nca_count(), 1);
        }

        // Trimmed retail XCI: CardHeader[0x130] = 0xF000 or unadjusted 0x10000 -> root at 0xF000.
        let trimmed_root_offset = 0xF000usize;
        for raw_addr in [0xF000u64, 0x10000u64] {
            let mut image = vec![0u8; trimmed_root_offset + root.len()];
            image[0x100..0x104].copy_from_slice(b"HEAD");
            image[0x110..0x118].copy_from_slice(b"TRETXCI1");
            image[0x130..0x138].copy_from_slice(&raw_addr.to_le_bytes());
            image[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
            image[0x140..0x160].copy_from_slice(&root_hash);
            image[trimmed_root_offset..].copy_from_slice(&root);
            let source = SliceSource::new(&image);
            let inspection = XciReader::parse(&source).unwrap();
            assert_eq!(inspection.root_hfs0_offset, trimmed_root_offset as u64);
            assert_eq!(inspection.secure_nca_count(), 1);
        }
    }
}
