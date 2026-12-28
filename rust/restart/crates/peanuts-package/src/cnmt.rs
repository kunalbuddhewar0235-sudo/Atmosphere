//! Bounded CNMT (PackagedContentMeta) parsing and content verification.
//!
//! The parser handles the fixed 0x20-byte header, version-specific
//! PackagedContentInfo records, ContentMetaInfo records, opaque extended
//! headers/data, and the trailing SHA-256 digest. Digest verification is
//! explicit: an unkeyed hash is not publisher authentication.

use sha2::{Digest, Sha256};

/// Fixed CNMT header size.
pub const CNMT_HEADER_BYTES: usize = 0x20;
/// PackagedContentInfo record size.
pub const CNMT_CONTENT_INFO_BYTES: usize = 0x38;
/// ContentMetaInfo record size.
pub const CNMT_META_INFO_BYTES: usize = 0x10;
/// Trailing CNMT digest size.
pub const CNMT_DIGEST_BYTES: usize = 0x20;
/// Maximum content records accepted from one CNMT.
pub const MAX_CNMT_CONTENTS: usize = 16_384;
/// Maximum related content-meta records accepted from one CNMT.
pub const MAX_CNMT_META_RECORDS: usize = 16_384;

/// Firmware-era interpretation of PackagedContentInfo's size/attributes fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CnmtFormat {
    /// Firmware 1.0.0–14.1.2: six-byte size, no content-attributes byte.
    Legacy,
    /// Firmware 15.0.0 and later: five-byte size plus content-attributes byte.
    Firmware15Plus,
}

/// Parsed CNMT header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CnmtHeader {
    /// Content title ID.
    pub id: u64,
    /// Content-meta version.
    pub version: u32,
    /// ContentMetaType as stored in the CNMT.
    pub meta_type: u8,
    /// ContentMetaPlatform (reserved before firmware 17.0.0).
    pub platform: u8,
    /// Byte length of the content-meta-type-specific extended header.
    pub extended_header_size: u16,
    /// Number of PackagedContentInfo records.
    pub content_count: u16,
    /// Number of ContentMetaInfo records.
    pub content_meta_count: u16,
    /// Content-meta attributes.
    pub attributes: u8,
    /// Required download system version.
    pub required_download_system_version: u32,
}

/// One PackagedContentInfo record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CnmtContentInfo {
    /// SHA-256 digest of the referenced content file.
    pub hash: [u8; 32],
    /// NCA content ID (the identifier used for the content filename).
    pub content_id: [u8; 16],
    /// Referenced content size in bytes.
    pub size: u64,
    /// Content attributes (introduced in firmware 15.0.0).
    pub content_attributes: u8,
    /// Content type as stored in the CNMT.
    pub content_type: u8,
    /// Content ID offset.
    pub id_offset: u8,
}

/// One related ContentMetaInfo record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CnmtContentMetaInfo {
    /// Related content title ID.
    pub id: u64,
    /// Related content-meta version.
    pub version: u32,
    /// Related ContentMetaType.
    pub meta_type: u8,
    /// Related content-meta attributes.
    pub attributes: u8,
    /// Reserved 16-bit field, preserved for format inspection.
    pub reserved: u16,
}

/// CNMT parsing or verification error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CnmtError {
    /// The input cannot contain a fixed header and trailing digest.
    TruncatedFile,
    /// A field or table extends beyond the CNMT body.
    OutOfBounds,
    /// Record counts exceed the configured parser limits.
    RecordLimitExceeded,
    /// A bounded parser allocation failed.
    AllocationFailed,
    /// The supplied content file length differs from the CNMT record.
    ContentSizeMismatch,
    /// The supplied content file hash differs from the CNMT record.
    ContentHashMismatch,
    /// The trailing CNMT SHA-256 digest does not match the metadata body.
    DigestMismatch,
}

/// Parsed CNMT metadata borrowing extended-header/data bytes from its source.
#[derive(Debug)]
pub struct CnmtArchive<'a> {
    source: &'a [u8],
    header: CnmtHeader,
    extended_header: &'a [u8],
    contents: Vec<CnmtContentInfo>,
    content_meta: Vec<CnmtContentMetaInfo>,
    extended_data: &'a [u8],
    digest: [u8; CNMT_DIGEST_BYTES],
}

impl<'a> CnmtArchive<'a> {
    /// Parses a CNMT without copying its extended data.
    ///
    /// The firmware layout must be supplied by the caller. The parser does not
    /// infer the size encoding from metadata bytes because both encodings use
    /// the same 0x38-byte record size.
    pub fn parse(source: &'a [u8], format: CnmtFormat) -> Result<Self, CnmtError> {
        if source.len() < CNMT_HEADER_BYTES + CNMT_DIGEST_BYTES {
            return Err(CnmtError::TruncatedFile);
        }
        let digest_offset = source.len() - CNMT_DIGEST_BYTES;
        let header_bytes = source.get(..CNMT_HEADER_BYTES).ok_or(CnmtError::TruncatedFile)?;

        let header = CnmtHeader {
            id: read_u64(header_bytes, 0)?,
            version: read_u32(header_bytes, 8)?,
            meta_type: header_bytes[0x0C],
            platform: header_bytes[0x0D],
            extended_header_size: read_u16(header_bytes, 0x0E)?,
            content_count: read_u16(header_bytes, 0x10)?,
            content_meta_count: read_u16(header_bytes, 0x12)?,
            attributes: header_bytes[0x14],
            required_download_system_version: read_u32(header_bytes, 0x18)?,
        };

        let content_count = usize::from(header.content_count);
        let meta_count = usize::from(header.content_meta_count);
        if content_count > MAX_CNMT_CONTENTS || meta_count > MAX_CNMT_META_RECORDS {
            return Err(CnmtError::RecordLimitExceeded);
        }

        let extended_header_start = CNMT_HEADER_BYTES;
        let extended_header_end = extended_header_start
            .checked_add(usize::from(header.extended_header_size))
            .ok_or(CnmtError::OutOfBounds)?;
        if extended_header_end > digest_offset {
            return Err(CnmtError::OutOfBounds);
        }
        let extended_header = source
            .get(extended_header_start..extended_header_end)
            .ok_or(CnmtError::OutOfBounds)?;

        let content_table_bytes = content_count
            .checked_mul(CNMT_CONTENT_INFO_BYTES)
            .ok_or(CnmtError::OutOfBounds)?;
        let content_table_end = extended_header_end
            .checked_add(content_table_bytes)
            .ok_or(CnmtError::OutOfBounds)?;
        if content_table_end > digest_offset {
            return Err(CnmtError::OutOfBounds);
        }

        let meta_table_bytes = meta_count
            .checked_mul(CNMT_META_INFO_BYTES)
            .ok_or(CnmtError::OutOfBounds)?;
        let meta_table_end = content_table_end
            .checked_add(meta_table_bytes)
            .ok_or(CnmtError::OutOfBounds)?;
        if meta_table_end > digest_offset {
            return Err(CnmtError::OutOfBounds);
        }

        let mut contents = Vec::new();
        contents.try_reserve_exact(content_count)
            .map_err(|_| CnmtError::AllocationFailed)?;
        for index in 0..content_count {
            let entry_start = extended_header_end
                .checked_add(index.checked_mul(CNMT_CONTENT_INFO_BYTES)
                    .ok_or(CnmtError::OutOfBounds)?)
                .ok_or(CnmtError::OutOfBounds)?;
            let entry_end = entry_start
                .checked_add(CNMT_CONTENT_INFO_BYTES)
                .ok_or(CnmtError::OutOfBounds)?;
            let entry = source.get(entry_start..entry_end).ok_or(CnmtError::OutOfBounds)?;

            let mut hash = [0u8; 32];
            hash.copy_from_slice(&entry[0..0x20]);
            let mut content_id = [0u8; 16];
            content_id.copy_from_slice(&entry[0x20..0x30]);

            let (size, content_attributes) = match format {
                CnmtFormat::Legacy => (read_u48(entry, 0x30)?, 0),
                CnmtFormat::Firmware15Plus => {
                    (read_u40(entry, 0x30)?, entry[0x35])
                }
            };

            contents.push(CnmtContentInfo {
                hash,
                content_id,
                size,
                content_attributes,
                content_type: entry[0x36],
                id_offset: entry[0x37],
            });
        }

        let mut content_meta = Vec::new();
        content_meta.try_reserve_exact(meta_count)
            .map_err(|_| CnmtError::AllocationFailed)?;
        for index in 0..meta_count {
            let record_start = content_table_end
                .checked_add(index.checked_mul(CNMT_META_INFO_BYTES)
                    .ok_or(CnmtError::OutOfBounds)?)
                .ok_or(CnmtError::OutOfBounds)?;
            let record_end = record_start
                .checked_add(CNMT_META_INFO_BYTES)
                .ok_or(CnmtError::OutOfBounds)?;
            let record = source.get(record_start..record_end).ok_or(CnmtError::OutOfBounds)?;
            content_meta.push(CnmtContentMetaInfo {
                id: read_u64(record, 0)?,
                version: read_u32(record, 8)?,
                meta_type: record[0x0C],
                attributes: record[0x0D],
                reserved: read_u16(record, 0x0E)?,
            });
        }

        let extended_data = source.get(meta_table_end..digest_offset)
            .ok_or(CnmtError::OutOfBounds)?;
        let mut digest = [0u8; CNMT_DIGEST_BYTES];
        digest.copy_from_slice(
            source.get(digest_offset..).ok_or(CnmtError::TruncatedFile)?
        );

        Ok(Self {
            source,
            header,
            extended_header,
            contents,
            content_meta,
            extended_data,
            digest,
        })
    }

    /// Returns parsed fixed-header fields.
    pub const fn header(&self) -> CnmtHeader {
        self.header
    }

    /// Returns the raw type-specific extended header.
    pub const fn extended_header(&self) -> &'a [u8] {
        self.extended_header
    }

    /// Returns the parsed content records.
    pub fn contents(&self) -> &[CnmtContentInfo] {
        &self.contents
    }

    /// Returns the parsed related content-meta records.
    pub fn related_content_meta(&self) -> &[CnmtContentMetaInfo] {
        &self.content_meta
    }

    /// Returns type-specific extended data without interpreting unknown versions.
    pub const fn extended_data(&self) -> &'a [u8] {
        self.extended_data
    }

    /// Returns the stored trailing SHA-256 digest.
    pub const fn digest(&self) -> &[u8; CNMT_DIGEST_BYTES] {
        &self.digest
    }

    /// Returns the original CNMT bytes, including the trailing digest.
    pub const fn source(&self) -> &'a [u8] {
        self.source
    }

    /// Verifies the trailing digest against all preceding CNMT bytes.
    ///
    /// This detects accidental or malicious modification without a keyed trust
    /// chain; it does not establish publisher authenticity.
    pub fn verify_digest(&self) -> Result<(), CnmtError> {
        let body_len = self.source.len()
            .checked_sub(CNMT_DIGEST_BYTES)
            .ok_or(CnmtError::TruncatedFile)?;
        let computed: [u8; 32] = Sha256::digest(&self.source[..body_len]).into();
        if computed != self.digest {
            return Err(CnmtError::DigestMismatch);
        }
        Ok(())
    }

    /// Verifies one referenced content file's declared size and SHA-256 hash.
    pub fn verify_content(&self, index: usize, content: &[u8]) -> Result<(), CnmtError> {
        let record = self.contents.get(index).ok_or(CnmtError::OutOfBounds)?;
        let actual_size = u64::try_from(content.len()).map_err(|_| CnmtError::ContentSizeMismatch)?;
        if actual_size != record.size {
            return Err(CnmtError::ContentSizeMismatch);
        }
        let actual_hash: [u8; 32] = Sha256::digest(content).into();
        if actual_hash != record.hash {
            return Err(CnmtError::ContentHashMismatch);
        }
        Ok(())
    }

    /// Finds a content record by its 16-byte content ID.
    pub fn find_content(&self, content_id: &[u8; 16]) -> Option<(usize, &CnmtContentInfo)> {
        self.contents.iter().enumerate()
            .find(|(_, entry)| &entry.content_id == content_id)
    }
}

fn read_u16(source: &[u8], offset: usize) -> Result<u16, CnmtError> {
    let end = offset.checked_add(2).ok_or(CnmtError::OutOfBounds)?;
    let bytes = source.get(offset..end).ok_or(CnmtError::OutOfBounds)?;
    let raw: [u8; 2] = bytes.try_into().map_err(|_| CnmtError::OutOfBounds)?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(source: &[u8], offset: usize) -> Result<u32, CnmtError> {
    let end = offset.checked_add(4).ok_or(CnmtError::OutOfBounds)?;
    let bytes = source.get(offset..end).ok_or(CnmtError::OutOfBounds)?;
    let raw: [u8; 4] = bytes.try_into().map_err(|_| CnmtError::OutOfBounds)?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(source: &[u8], offset: usize) -> Result<u64, CnmtError> {
    let end = offset.checked_add(8).ok_or(CnmtError::OutOfBounds)?;
    let bytes = source.get(offset..end).ok_or(CnmtError::OutOfBounds)?;
    let raw: [u8; 8] = bytes.try_into().map_err(|_| CnmtError::OutOfBounds)?;
    Ok(u64::from_le_bytes(raw))
}

fn read_u48(source: &[u8], offset: usize) -> Result<u64, CnmtError> {
    let bytes = source.get(offset..offset.checked_add(6).ok_or(CnmtError::OutOfBounds)?)
        .ok_or(CnmtError::OutOfBounds)?;
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        value |= u64::from(*byte) << (index * 8);
    }
    Ok(value)
}

fn read_u40(source: &[u8], offset: usize) -> Result<u64, CnmtError> {
    let bytes = source.get(offset..offset.checked_add(5).ok_or(CnmtError::OutOfBounds)?)
        .ok_or(CnmtError::OutOfBounds)?;
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        value |= u64::from(*byte) << (index * 8);
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTENT: &[u8] = b"controlled test NCA bytes";

    fn fixture(format: CnmtFormat) -> Vec<u8> {
        let extended_header = [0x11, 0x22, 0x33, 0x44];
        let extended_data = [0xa1, 0xa2, 0xa3];
        let header_size = CNMT_HEADER_BYTES + extended_header.len();
        let mut bytes = vec![
            0u8;
            header_size + CNMT_CONTENT_INFO_BYTES + CNMT_META_INFO_BYTES
                + extended_data.len() + CNMT_DIGEST_BYTES
        ];
        bytes[0..8].copy_from_slice(&0x0100_0000_0000_1000u64.to_le_bytes());
        bytes[8..12].copy_from_slice(&5u32.to_le_bytes());
        bytes[0x0C] = 0x80;
        bytes[0x0D] = 1;
        bytes[0x0E..0x10].copy_from_slice(&(extended_header.len() as u16).to_le_bytes());
        bytes[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
        bytes[0x14] = 3;
        bytes[0x18..0x1C].copy_from_slice(&0x1234u32.to_le_bytes());

        bytes[CNMT_HEADER_BYTES..header_size].copy_from_slice(&extended_header);

        let content = CONTENT;
        let content_entry = header_size;
        let hash: [u8; 32] = Sha256::digest(content).into();
        bytes[content_entry..content_entry + 0x20].copy_from_slice(&hash);
        for index in 0..16 {
            bytes[content_entry + 0x20 + index] = index as u8;
        }
        match format {
            CnmtFormat::Legacy => {
                let size = content.len() as u64;
                for index in 0..6 {
                    bytes[content_entry + 0x30 + index] = (size >> (index * 8)) as u8;
                }
            }
            CnmtFormat::Firmware15Plus => {
                let size = content.len() as u64;
                for index in 0..5 {
                    bytes[content_entry + 0x30 + index] = (size >> (index * 8)) as u8;
                }
                bytes[content_entry + 0x35] = 0x5a;
            }
        }
        bytes[content_entry + 0x36] = 1;
        bytes[content_entry + 0x37] = 2;

        let meta_start = content_entry + CNMT_CONTENT_INFO_BYTES;
        bytes[meta_start..meta_start + 8]
            .copy_from_slice(&0x0100_0000_0000_2000u64.to_le_bytes());
        bytes[meta_start + 8..meta_start + 12].copy_from_slice(&7u32.to_le_bytes());
        bytes[meta_start + 0x0C] = 0x81;
        bytes[meta_start + 0x0D] = 4;
        bytes[meta_start + 0x0E..meta_start + 0x10].copy_from_slice(&0u16.to_le_bytes());

        let extended_data_start = meta_start + CNMT_META_INFO_BYTES;
        bytes[extended_data_start..extended_data_start + extended_data.len()]
            .copy_from_slice(&extended_data);
        let digest_offset = bytes.len() - CNMT_DIGEST_BYTES;
        let digest: [u8; 32] = Sha256::digest(&bytes[..digest_offset]).into();
        bytes[digest_offset..].copy_from_slice(&digest);
        bytes
    }

    #[test]
    fn parses_firmware_15_layout_and_borrows_extension_data() {
        let source = fixture(CnmtFormat::Firmware15Plus);
        let parsed = CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("valid CNMT fixture rejected: {error:?}"),
        };
        assert_eq!(parsed.header().id, 0x0100_0000_0000_1000);
        assert_eq!(parsed.header().version, 5);
        assert_eq!(parsed.header().meta_type, 0x80);
        assert_eq!(parsed.contents().len(), 1);
        assert_eq!(parsed.contents()[0].size, CONTENT.len() as u64);
        assert_eq!(parsed.contents()[0].content_attributes, 0x5a);
        assert_eq!(parsed.related_content_meta().len(), 1);
        assert_eq!(parsed.related_content_meta()[0].version, 7);
        assert_eq!(parsed.extended_header(), &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(parsed.extended_data(), &[0xa1, 0xa2, 0xa3]);
        assert!(parsed.verify_digest().is_ok());
        assert!(parsed.verify_content(0, CONTENT).is_ok());
    }

    #[test]
    fn parses_legacy_48_bit_content_size() {
        let source = fixture(CnmtFormat::Legacy);
        let parsed = CnmtArchive::parse(&source, CnmtFormat::Legacy);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("valid legacy CNMT fixture rejected: {error:?}"),
        };
        assert_eq!(parsed.contents()[0].size, CONTENT.len() as u64);
        assert_eq!(parsed.contents()[0].content_attributes, 0);
        assert!(parsed.verify_digest().is_ok());
    }

    #[test]
    fn rejects_bad_trailing_digest() {
        let mut source = fixture(CnmtFormat::Firmware15Plus);
        let last = source.len() - 1;
        source[last] ^= 0x80;
        let parsed = CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("structurally valid CNMT rejected: {error:?}"),
        };
        assert_eq!(parsed.verify_digest(), Err(CnmtError::DigestMismatch));
    }

    #[test]
    fn verifies_referenced_content_hash_and_size() {
        let source = fixture(CnmtFormat::Firmware15Plus);
        let parsed = CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("valid CNMT fixture rejected: {error:?}"),
        };
        assert_eq!(parsed.verify_content(0, b"wrong NCA bytes"), Err(CnmtError::ContentSizeMismatch));
        assert_eq!(parsed.verify_content(0, b"controlled test NCA bytez"), Err(CnmtError::ContentHashMismatch));
    }

    #[test]
    fn rejects_truncated_record_tables() {
        let mut source = fixture(CnmtFormat::Firmware15Plus);
        source[0x10..0x12].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(
            CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus).err(),
            Some(CnmtError::OutOfBounds)
        );
    }

    #[test]
    fn rejects_excessive_record_counts() {
        let mut source = fixture(CnmtFormat::Firmware15Plus);
        source[0x10..0x12]
            .copy_from_slice(&((MAX_CNMT_CONTENTS + 1) as u16).to_le_bytes());
        assert_eq!(
            CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus).err(),
            Some(CnmtError::RecordLimitExceeded)
        );
    }

    #[test]
    fn rejects_extended_header_outside_metadata_body() {
        let mut source = fixture(CnmtFormat::Firmware15Plus);
        source[0x0E..0x10].copy_from_slice(&0xffffu16.to_le_bytes());
        assert_eq!(
            CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus).err(),
            Some(CnmtError::OutOfBounds)
        );
    }

    #[test]
    fn finds_referenced_content_by_id() {
        let source = fixture(CnmtFormat::Firmware15Plus);
        let parsed = CnmtArchive::parse(&source, CnmtFormat::Firmware15Plus);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("valid CNMT fixture rejected: {error:?}"),
        };
        let id = parsed.contents()[0].content_id;
        assert_eq!(parsed.find_content(&id).map(|(index, _)| index), Some(0));
    }
}
