//! Authenticated-structure parsing and AES-XTS header decryption for NCA2/NCA3.
//!
//! This module deliberately separates structural validity from cryptographic
//! authenticity. AES-XTS decrypts the metadata but does not authenticate it;
//! RSA signature verification and section-data decryption are separate stages.

use aes::cipher::{consts::{U16, U32}, Array, KeyInit};
use aes::Aes128;
use sha2::{Digest, Sha256};
use xts_mode::Xts128;

/// NCA metadata header size, excluding the two 0x100-byte RSA signatures.
pub const NCA_HEADER_BYTES: usize = 0x400;
/// Encrypted metadata area: NCA header plus four section headers.
pub const NCA_ENCRYPTED_HEADER_BYTES: usize = 0xC00;
/// XTS data-unit size used by NCA metadata.
pub const NCA_SECTOR_BYTES: usize = 0x200;
/// Number of section-table entries and filesystem headers.
pub const NCA_SECTION_COUNT: usize = 4;

const MAGIC_OFFSET: usize = 0x200;
const DISTRIBUTION_OFFSET: usize = 0x204;
const CONTENT_TYPE_OFFSET: usize = 0x205;
const KEY_GENERATION_OLD_OFFSET: usize = 0x206;
const KEY_AREA_INDEX_OFFSET: usize = 0x207;
const CONTENT_SIZE_OFFSET: usize = 0x208;
const PROGRAM_ID_OFFSET: usize = 0x210;
const CONTENT_INDEX_OFFSET: usize = 0x218;
const SDK_VERSION_OFFSET: usize = 0x21C;
const KEY_GENERATION_OFFSET: usize = 0x220;
const SIGNATURE_KEY_GENERATION_OFFSET: usize = 0x221;
const RIGHTS_ID_OFFSET: usize = 0x230;
const SECTION_ENTRIES_OFFSET: usize = 0x240;
const SECTION_HASHES_OFFSET: usize = 0x280;
const ENCRYPTED_KEY_AREA_OFFSET: usize = 0x300;
const FS_HEADERS_OFFSET: usize = NCA_HEADER_BYTES;

/// NCA metadata parsing or integrity-validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcaError {
    /// The supplied NCA is shorter than its encrypted metadata area.
    TruncatedHeader,
    /// The encrypted header did not decrypt to a supported NCA2/NCA3 header.
    InvalidMagic,
    /// The header contains an unsupported distribution type.
    InvalidDistributionType,
    /// The header contains an unsupported content type.
    InvalidContentType,
    /// The declared NCA size is smaller than the metadata area or larger than
    /// the backing file.
    InvalidContentSize,
    /// A section has a zero, reversed, overlapping, or out-of-file range.
    InvalidSectionRange,
    /// A present section's filesystem header uses an unsupported version.
    UnsupportedFsHeaderVersion,
    /// A present section uses an unknown filesystem type.
    UnsupportedFsType,
    /// A present section uses an unknown hash type.
    UnsupportedHashType,
    /// A present section uses an unknown encryption type.
    UnsupportedEncryptionType,
    /// The filesystem-header SHA-256 digest does not match the NCA header.
    SectionHeaderHashMismatch,
    /// AES-XTS key handling failed due to an invalid key length.
    InvalidHeaderKey,
    /// Integer conversion or offset arithmetic overflowed.
    ArithmeticOverflow,
}

/// Recognized NCA metadata generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NcaVersion {
    /// NCA2: section headers are XTS data units indexed independently at zero.
    Nca2,
    /// NCA3: section headers continue XTS data-unit indexing after the NCA header.
    Nca3,
}

/// A validated NCA section range, in bytes relative to the start of the NCA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaSectionEntry {
    /// First 0x200-byte media block, inclusive.
    pub start_sector: u32,
    /// First 0x200-byte media block after the section, exclusive.
    pub end_sector: u32,
    /// Byte offset from the beginning of the NCA.
    pub byte_offset: u64,
    /// Section length in bytes.
    pub byte_len: u64,
}

/// Parsed 0x200-byte filesystem header belonging to one NCA section.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaFsHeader {
    /// Filesystem-header version (currently 2).
    pub version: u16,
    /// 0 = RomFS, 1 = PartitionFS.
    pub fs_type: u8,
    /// Filesystem hash method.
    pub hash_type: u8,
    /// Filesystem section encryption method.
    pub encryption_type: u8,
    /// Metadata hash method introduced in newer firmware versions.
    pub metadata_hash_type: u8,
    raw: [u8; NCA_SECTOR_BYTES],
}

impl NcaFsHeader {
    /// Returns the complete decrypted filesystem header.
    pub const fn as_bytes(&self) -> &[u8; NCA_SECTOR_BYTES] {
        &self.raw
    }
}

/// One section with a validated range and parsed filesystem header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NcaSection {
    /// Validated data range.
    pub entry: NcaSectionEntry,
    /// Decrypted filesystem metadata.
    pub fs_header: NcaFsHeader,
}

/// Decrypted, structurally validated NCA header metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NcaHeader {
    /// NCA2 or NCA3 layout.
    pub version: NcaVersion,
    /// 0 = download, 1 = game card.
    pub distribution_type: u8,
    /// 0 = program, 1 = meta, 2 = control, 3 = manual, 4 = data, 5 = public data.
    pub content_type: u8,
    /// Legacy key-generation field at 0x206.
    pub key_generation_old: u8,
    /// 0 = application, 1 = ocean, 2 = system.
    pub key_area_encryption_key_index: u8,
    /// Declared NCA file size.
    pub content_size: u64,
    /// Program/title ID.
    pub program_id: u64,
    /// Content index.
    pub content_index: u32,
    /// SDK/add-on version field.
    pub sdk_addon_version: u32,
    /// Master-key generation field.
    pub key_generation: u8,
    /// RSA signature-key generation field.
    pub signature_key_generation: u8,
    /// Rights ID; all-zero means no rights-ID/title-key path.
    pub rights_id: [u8; 16],
    /// Encrypted 0x40-byte key area. It is intentionally not decrypted here.
    pub encrypted_key_area: [u8; 0x40],
    /// The two 0x100-byte RSA signatures, still requiring trust-anchor validation.
    pub fixed_key_signature: [u8; 0x100],
    /// The NPDM-key signature, still requiring an NPDM trust/key path.
    pub npdm_key_signature: [u8; 0x100],
    sections: [Option<NcaSection>; NCA_SECTION_COUNT],
    fs_headers: [[u8; NCA_SECTOR_BYTES]; NCA_SECTION_COUNT],
}

impl NcaHeader {
    /// Decrypts an NCA header using the supplied 32-byte header XTS key.
    ///
    /// NCA3 decrypts the first two sectors with data-unit indexes 0 and 1,
    /// then decrypts the four section headers using indexes 2 through 5.
    /// NCA2 uses index 0 independently for each section header.
    ///
    /// The caller supplies its own key material. No key files are read here.
    pub fn decrypt(source: &[u8], header_key: &[u8; 32]) -> Result<Self, NcaError> {
        if source.len() < NCA_ENCRYPTED_HEADER_BYTES {
            return Err(NcaError::TruncatedHeader);
        }

        let key = Array::<u8, U32>(*header_key);
        let (key_one, key_two) = key.split::<U16>();
        let xts = Xts128::<Aes128>::new(
            Aes128::new(&key_one),
            Aes128::new(&key_two),
        );

        let mut decrypted = [0u8; NCA_ENCRYPTED_HEADER_BYTES];
        decrypted.copy_from_slice(&source[..NCA_ENCRYPTED_HEADER_BYTES]);

        xts.decrypt_area(
            &mut decrypted[..NCA_HEADER_BYTES],
            NCA_SECTOR_BYTES,
            0,
            nintendo_tweak,
        );

        let version = match &decrypted[MAGIC_OFFSET..MAGIC_OFFSET + 4] {
            b"NCA3" => NcaVersion::Nca3,
            b"NCA2" => NcaVersion::Nca2,
            _ => return Err(NcaError::InvalidMagic),
        };

        match version {
            NcaVersion::Nca3 => {
                xts.decrypt_area(
                    &mut decrypted[NCA_HEADER_BYTES..NCA_ENCRYPTED_HEADER_BYTES],
                    NCA_SECTOR_BYTES,
                    2,
                    nintendo_tweak,
                );
            }
            NcaVersion::Nca2 => {
                for section_index in 0..NCA_SECTION_COUNT {
                    let start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
                    let end = start + NCA_SECTOR_BYTES;
                    xts.decrypt_area(
                        &mut decrypted[start..end],
                        NCA_SECTOR_BYTES,
                        0,
                        nintendo_tweak,
                    );
                }
            }
        }

        Self::parse_decrypted(source.len(), &decrypted)
    }

    /// Parses an already-decrypted NCA metadata area.
    ///
    /// This is useful for deterministic format tests and for callers that
    /// obtain plaintext metadata from a separately audited storage layer.
    pub fn parse_decrypted(
        source_len: usize,
        decrypted: &[u8],
    ) -> Result<Self, NcaError> {
        if decrypted.len() < NCA_ENCRYPTED_HEADER_BYTES {
            return Err(NcaError::TruncatedHeader);
        }

        let version = match &decrypted[MAGIC_OFFSET..MAGIC_OFFSET + 4] {
            b"NCA3" => NcaVersion::Nca3,
            b"NCA2" => NcaVersion::Nca2,
            _ => return Err(NcaError::InvalidMagic),
        };

        let distribution_type = decrypted[DISTRIBUTION_OFFSET];
        if distribution_type > 1 {
            return Err(NcaError::InvalidDistributionType);
        }
        let content_type = decrypted[CONTENT_TYPE_OFFSET];
        if content_type > 5 {
            return Err(NcaError::InvalidContentType);
        }

        let content_size = read_u64(decrypted, CONTENT_SIZE_OFFSET)?;
        let source_len = u64::try_from(source_len).map_err(|_| NcaError::ArithmeticOverflow)?;
        if content_size < NCA_ENCRYPTED_HEADER_BYTES as u64 || content_size > source_len {
            return Err(NcaError::InvalidContentSize);
        }

        let mut sections = [None; NCA_SECTION_COUNT];
        let mut fs_headers = [[0u8; NCA_SECTOR_BYTES]; NCA_SECTION_COUNT];

        for section_index in 0..NCA_SECTION_COUNT {
            let entry_offset = SECTION_ENTRIES_OFFSET + section_index * 0x10;
            let start_sector = read_u32(decrypted, entry_offset)?;
            let end_sector = read_u32(decrypted, entry_offset + 4)?;

            if start_sector == 0 && end_sector == 0 {
                continue;
            }
            if start_sector == 0 || end_sector <= start_sector {
                return Err(NcaError::InvalidSectionRange);
            }

            let byte_offset = u64::from(start_sector)
                .checked_mul(NCA_SECTOR_BYTES as u64)
                .ok_or(NcaError::ArithmeticOverflow)?;
            let byte_end = u64::from(end_sector)
                .checked_mul(NCA_SECTOR_BYTES as u64)
                .ok_or(NcaError::ArithmeticOverflow)?;
            if byte_offset < NCA_ENCRYPTED_HEADER_BYTES as u64 || byte_end > content_size {
                return Err(NcaError::InvalidSectionRange);
            }
            let byte_len = byte_end.checked_sub(byte_offset)
                .ok_or(NcaError::InvalidSectionRange)?;

            let fs_start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
            let fs_end = fs_start + NCA_SECTOR_BYTES;
            fs_headers[section_index].copy_from_slice(&decrypted[fs_start..fs_end]);

            let fs_hash_offset = SECTION_HASHES_OFFSET + section_index * 0x20;
            let expected_hash = &decrypted[fs_hash_offset..fs_hash_offset + 0x20];
            let actual_hash: [u8; 32] = Sha256::digest(&fs_headers[section_index]).into();
            if expected_hash != actual_hash {
                return Err(NcaError::SectionHeaderHashMismatch);
            }

            let fs_header = parse_fs_header(fs_headers[section_index])?;
            sections[section_index] = Some(NcaSection {
                entry: NcaSectionEntry {
                    start_sector,
                    end_sector,
                    byte_offset,
                    byte_len,
                },
                fs_header,
            });
        }

        for left_index in 0..NCA_SECTION_COUNT {
            let Some(left) = sections[left_index] else {
                continue;
            };
            let left_end = left.entry.byte_offset
                .checked_add(left.entry.byte_len)
                .ok_or(NcaError::ArithmeticOverflow)?;
            for right in sections.iter().skip(left_index + 1).flatten() {
                let right_end = right.entry.byte_offset
                    .checked_add(right.entry.byte_len)
                    .ok_or(NcaError::ArithmeticOverflow)?;
                if left.entry.byte_offset < right_end && right.entry.byte_offset < left_end {
                    return Err(NcaError::InvalidSectionRange);
                }
            }
        }

        let mut rights_id = [0u8; 16];
        rights_id.copy_from_slice(
            &decrypted[RIGHTS_ID_OFFSET..RIGHTS_ID_OFFSET + rights_id.len()]
        );

        let mut encrypted_key_area = [0u8; 0x40];
        encrypted_key_area.copy_from_slice(
            &decrypted[ENCRYPTED_KEY_AREA_OFFSET..ENCRYPTED_KEY_AREA_OFFSET + 0x40]
        );

        let mut fixed_key_signature = [0u8; 0x100];
        fixed_key_signature.copy_from_slice(&decrypted[..0x100]);
        let mut npdm_key_signature = [0u8; 0x100];
        npdm_key_signature.copy_from_slice(&decrypted[0x100..0x200]);

        Ok(Self {
            version,
            distribution_type,
            content_type,
            key_generation_old: decrypted[KEY_GENERATION_OLD_OFFSET],
            key_area_encryption_key_index: decrypted[KEY_AREA_INDEX_OFFSET],
            content_size,
            program_id: read_u64(decrypted, PROGRAM_ID_OFFSET)?,
            content_index: read_u32(decrypted, CONTENT_INDEX_OFFSET)?,
            sdk_addon_version: read_u32(decrypted, SDK_VERSION_OFFSET)?,
            key_generation: decrypted[KEY_GENERATION_OFFSET],
            signature_key_generation: decrypted[SIGNATURE_KEY_GENERATION_OFFSET],
            rights_id,
            encrypted_key_area,
            fixed_key_signature,
            npdm_key_signature,
            sections,
            fs_headers,
        })
    }

    /// Returns a parsed section by its zero-based slot (0..4).
    pub fn section(&self, index: usize) -> Option<&NcaSection> {
        self.sections.get(index).and_then(Option::as_ref)
    }

    /// Returns all four section slots, preserving their original indexes.
    pub const fn sections(&self) -> &[Option<NcaSection>; NCA_SECTION_COUNT] {
        &self.sections
    }

    /// Returns the decrypted filesystem-header bytes for a section slot.
    pub fn filesystem_header_bytes(&self, index: usize) -> Option<&[u8; NCA_SECTOR_BYTES]> {
        self.fs_headers.get(index)
    }

    /// Returns true when the NCA carries a non-zero rights ID.
    pub fn has_rights_id(&self) -> bool {
        self.rights_id.iter().any(|byte| *byte != 0)
    }
}

/// Borrowed NCA image paired with its decrypted metadata.
#[derive(Debug)]
pub struct NcaArchive<'a> {
    source: &'a [u8],
    header: NcaHeader,
}

impl<'a> NcaArchive<'a> {
    /// Decrypts and validates the NCA header while retaining borrowed file data.
    pub fn open(source: &'a [u8], header_key: &[u8; 32]) -> Result<Self, NcaError> {
        let header = NcaHeader::decrypt(source, header_key)?;
        Ok(Self { source, header })
    }

    /// Parses a plaintext header and retains the original backing image.
    pub fn open_decrypted(
        source: &'a [u8],
        decrypted_header: &[u8],
    ) -> Result<Self, NcaError> {
        let header = NcaHeader::parse_decrypted(source.len(), decrypted_header)?;
        Ok(Self { source, header })
    }

    /// Returns validated NCA metadata.
    pub const fn header(&self) -> &NcaHeader {
        &self.header
    }

    /// Returns a borrowed byte view of a validated section.
    pub fn section_bytes(&self, index: usize) -> Option<&'a [u8]> {
        let section = self.header.section(index)?;
        let start = usize::try_from(section.entry.byte_offset).ok()?;
        let end = start.checked_add(usize::try_from(section.entry.byte_len).ok()?)?;
        self.source.get(start..end)
    }
}

fn parse_fs_header(raw: [u8; NCA_SECTOR_BYTES]) -> Result<NcaFsHeader, NcaError> {
    let version = u16::from_le_bytes([raw[0], raw[1]]);
    if version != 2 {
        return Err(NcaError::UnsupportedFsHeaderVersion);
    }
    let fs_type = raw[2];
    if fs_type > 1 {
        return Err(NcaError::UnsupportedFsType);
    }
    let hash_type = raw[3];
    if hash_type > 6 {
        return Err(NcaError::UnsupportedHashType);
    }
    let encryption_type = raw[4];
    if encryption_type > 6 {
        return Err(NcaError::UnsupportedEncryptionType);
    }
    let metadata_hash_type = raw[5];
    if metadata_hash_type > 1 {
        return Err(NcaError::UnsupportedHashType);
    }

    Ok(NcaFsHeader {
        version,
        fs_type,
        hash_type,
        encryption_type,
        metadata_hash_type,
        raw,
    })
}

fn read_u32(source: &[u8], offset: usize) -> Result<u32, NcaError> {
    let end = offset.checked_add(4).ok_or(NcaError::ArithmeticOverflow)?;
    let bytes = source.get(offset..end).ok_or(NcaError::TruncatedHeader)?;
    let raw: [u8; 4] = bytes.try_into().map_err(|_| NcaError::TruncatedHeader)?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(source: &[u8], offset: usize) -> Result<u64, NcaError> {
    let end = offset.checked_add(8).ok_or(NcaError::ArithmeticOverflow)?;
    let bytes = source.get(offset..end).ok_or(NcaError::TruncatedHeader)?;
    let raw: [u8; 8] = bytes.try_into().map_err(|_| NcaError::TruncatedHeader)?;
    Ok(u64::from_le_bytes(raw))
}

// Nintendo's NCA metadata XTS tweak serializes the sector index big-endian.
fn nintendo_tweak(sector_index: u128) -> Array<u8, U16> {
    Array(sector_index.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_KEY: [u8; 32] = [0x4d; 32];

    fn build_decrypted_header(version: NcaVersion) -> [u8; NCA_ENCRYPTED_HEADER_BYTES] {
        let mut bytes = [0u8; NCA_ENCRYPTED_HEADER_BYTES];
        bytes[MAGIC_OFFSET..MAGIC_OFFSET + 4].copy_from_slice(match version {
            NcaVersion::Nca2 => b"NCA2",
            NcaVersion::Nca3 => b"NCA3",
        });
        bytes[DISTRIBUTION_OFFSET] = 0;
        bytes[CONTENT_TYPE_OFFSET] = 0;
        bytes[KEY_GENERATION_OLD_OFFSET] = 2;
        bytes[KEY_AREA_INDEX_OFFSET] = 0;
        bytes[CONTENT_SIZE_OFFSET..CONTENT_SIZE_OFFSET + 8]
            .copy_from_slice(&0x3000u64.to_le_bytes());
        bytes[PROGRAM_ID_OFFSET..PROGRAM_ID_OFFSET + 8]
            .copy_from_slice(&0x0100_0000_0000_1000u64.to_le_bytes());
        bytes[CONTENT_INDEX_OFFSET..CONTENT_INDEX_OFFSET + 4]
            .copy_from_slice(&3u32.to_le_bytes());
        bytes[SDK_VERSION_OFFSET..SDK_VERSION_OFFSET + 4]
            .copy_from_slice(&0x0012_0000u32.to_le_bytes());
        bytes[KEY_GENERATION_OFFSET] = 0x17;
        bytes[SIGNATURE_KEY_GENERATION_OFFSET] = 0x09;

        let section_slot = 0usize;
        let entry_offset = SECTION_ENTRIES_OFFSET + section_slot * 0x10;
        bytes[entry_offset..entry_offset + 4].copy_from_slice(&8u32.to_le_bytes());
        bytes[entry_offset + 4..entry_offset + 8].copy_from_slice(&16u32.to_le_bytes());

        let fs_start = FS_HEADERS_OFFSET + section_slot * NCA_SECTOR_BYTES;
        bytes[fs_start..fs_start + 2].copy_from_slice(&2u16.to_le_bytes());
        bytes[fs_start + 2] = 1;
        bytes[fs_start + 3] = 2;
        bytes[fs_start + 4] = 3;
        let digest: [u8; 32] = Sha256::digest(&bytes[fs_start..fs_start + NCA_SECTOR_BYTES]).into();
        let hash_start = SECTION_HASHES_OFFSET + section_slot * 0x20;
        bytes[hash_start..hash_start + 0x20].copy_from_slice(&digest);

        bytes
    }

    fn encrypt_header(
        mut plain: [u8; NCA_ENCRYPTED_HEADER_BYTES],
        version: NcaVersion,
    ) -> [u8; NCA_ENCRYPTED_HEADER_BYTES] {
        let key = Array::<u8, U32>(TEST_KEY);
        let (key_one, key_two) = key.split::<U16>();
        let xts = Xts128::<Aes128>::new(
            Aes128::new(&key_one),
            Aes128::new(&key_two),
        );
        xts.encrypt_area(
            &mut plain[..NCA_HEADER_BYTES],
            NCA_SECTOR_BYTES,
            0,
            nintendo_tweak,
        );
        match version {
            NcaVersion::Nca3 => xts.encrypt_area(
                &mut plain[NCA_HEADER_BYTES..],
                NCA_SECTOR_BYTES,
                2,
                nintendo_tweak,
            ),
            NcaVersion::Nca2 => {
                for section_index in 0..NCA_SECTION_COUNT {
                    let start = FS_HEADERS_OFFSET + section_index * NCA_SECTOR_BYTES;
                    let end = start + NCA_SECTOR_BYTES;
                    xts.encrypt_area(
                        &mut plain[start..end],
                        NCA_SECTOR_BYTES,
                        0,
                        nintendo_tweak,
                    );
                }
            }
        }
        plain
    }

    fn nca_fixture(version: NcaVersion) -> Vec<u8> {
        let encrypted = encrypt_header(build_decrypted_header(version), version);
        let mut file = vec![0u8; 0x2000];
        file[..NCA_ENCRYPTED_HEADER_BYTES].copy_from_slice(&encrypted);
        file
    }

    #[test]
    fn decrypts_nca3_header_with_contiguous_xts_sector_indexes() {
        let fixture = nca_fixture(NcaVersion::Nca3);
        let archive = NcaArchive::open(&fixture, &TEST_KEY);
        assert!(archive.is_ok());
        let archive = match archive {
            Ok(archive) => archive,
            Err(error) => panic!("NCA3 fixture rejected: {error:?}"),
        };
        assert_eq!(archive.header().version, NcaVersion::Nca3);
        assert_eq!(archive.header().program_id, 0x0100_0000_0000_1000);
        assert_eq!(archive.header().key_generation, 0x17);
        assert_eq!(archive.header().content_size, 0x2000);
        assert_eq!(archive.header().section(0).map(|s| s.entry.byte_offset), Some(0x1000));
        assert_eq!(archive.section_bytes(0).map(<[u8]>::len), Some(0x1000));
    }

    #[test]
    fn decrypts_nca2_section_headers_as_independent_xts_units() {
        let fixture = nca_fixture(NcaVersion::Nca2);
        let header = NcaHeader::decrypt(&fixture, &TEST_KEY);
        assert!(header.is_ok());
        assert_eq!(header.map(|parsed| parsed.version), Ok(NcaVersion::Nca2));
    }

    #[test]
    fn rejects_wrong_header_key() {
        let fixture = nca_fixture(NcaVersion::Nca3);
        let wrong_key = [0xA7; 32];
        assert_eq!(NcaHeader::decrypt(&fixture, &wrong_key), Err(NcaError::InvalidMagic));
    }

    #[test]
    fn rejects_truncated_metadata() {
        assert_eq!(
            NcaHeader::decrypt(&[0u8; NCA_ENCRYPTED_HEADER_BYTES - 1], &TEST_KEY),
            Err(NcaError::TruncatedHeader)
        );
    }

    #[test]
    fn rejects_section_header_hash_mismatch() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        header[SECTION_HASHES_OFFSET] ^= 0x80;
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::SectionHeaderHashMismatch)
        );
    }

    #[test]
    fn rejects_section_ranges_outside_declared_content_size() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        let entry_offset = SECTION_ENTRIES_OFFSET;
        header[entry_offset + 4..entry_offset + 8].copy_from_slice(&32u32.to_le_bytes());
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::InvalidSectionRange)
        );
    }

    #[test]
    fn rejects_overlapping_sections() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        header[CONTENT_SIZE_OFFSET..CONTENT_SIZE_OFFSET + 8]
            .copy_from_slice(&0x3000u64.to_le_bytes());
        let second_entry = SECTION_ENTRIES_OFFSET + 0x10;
        header[second_entry..second_entry + 4].copy_from_slice(&12u32.to_le_bytes());
        header[second_entry + 4..second_entry + 8].copy_from_slice(&20u32.to_le_bytes());
        let second_fs = FS_HEADERS_OFFSET + NCA_SECTOR_BYTES;
        header[second_fs..second_fs + 2].copy_from_slice(&2u16.to_le_bytes());
        let hash: [u8; 32] = Sha256::digest(&header[second_fs..second_fs + NCA_SECTOR_BYTES]).into();
        let hash_start = SECTION_HASHES_OFFSET + 0x20;
        header[hash_start..hash_start + 0x20].copy_from_slice(&hash);
        assert_eq!(
            NcaHeader::parse_decrypted(0x3000, &header),
            Err(NcaError::InvalidSectionRange)
        );
    }

    #[test]
    fn validates_nca_section_header_filesystem_fields() {
        let mut header = build_decrypted_header(NcaVersion::Nca3);
        let fs_start = FS_HEADERS_OFFSET;
        header[fs_start + 3] = 7;
        let hash: [u8; 32] = Sha256::digest(&header[fs_start..fs_start + NCA_SECTOR_BYTES]).into();
        header[SECTION_HASHES_OFFSET..SECTION_HASHES_OFFSET + 0x20].copy_from_slice(&hash);
        assert_eq!(
            NcaHeader::parse_decrypted(0x2000, &header),
            Err(NcaError::UnsupportedHashType)
        );
    }
}
