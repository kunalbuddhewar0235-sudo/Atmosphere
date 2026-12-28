//! Bounded, zero-copy package container metadata parsing.

mod cnmt;
pub use cnmt::{
    CNMT_CONTENT_INFO_BYTES, CNMT_HEADER_BYTES, CNMT_META_INFO_BYTES, CnmtArchive, CnmtContentInfo,
    CnmtContentMetaInfo, CnmtError, CnmtFormat, CnmtHeader,
};

mod nca;
pub use nca::{
    NCA_ENCRYPTED_HEADER_BYTES, NCA_HEADER_BYTES, NCA_SECTOR_BYTES, NCA_SECTION_COUNT,
    NcaArchive, NcaContentKey, NcaError, NcaFsHeader, NcaHeader, NcaKeyArea,
    NcaKeyAreaEncryptionKey, NcaSection,
    NcaSectionEntry,
    NcaVersion,
};

mod certificate;
pub use certificate::{
    MAX_ES_CERTIFICATE_CHAIN_BYTES, MAX_ES_CERTIFICATES, EsCertificate, EsCertificateChain,
    EsCertificateError, EsCertificatePublicKeyType, EsCertificateSignatureType,
    EsRootTrustAnchor, EsRootTrustAnchorKind, EsTicketSigningKey,
};

mod ticket;
pub use ticket::{
    MAX_TICKET_BYTES, MAX_TICKET_HMAC_KEY_BYTES, TICKET_FIXED_BODY_BYTES, Ticket, TicketError,
    TicketHmacKey, TicketPersonalizedKey, TicketSignatureType, TicketTitleKeyType, TicketCommonKeyMaterial,
};

use sha2::{Digest, Sha256};

/// Maximum number of directory records accepted from one PFS0 container.
pub const MAX_PFS0_ENTRIES: usize = 16_384;
/// Maximum PFS0 string-table size accepted by the parser.
pub const MAX_PFS0_STRING_TABLE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of directory records accepted from one HFS0 container.
pub const MAX_HFS0_ENTRIES: usize = 16_384;
/// Maximum HFS0 string-table size accepted by the parser.
pub const MAX_HFS0_STRING_TABLE_BYTES: usize = 4 * 1024 * 1024;

const PFS0_HEADER_BYTES: usize = 0x10;
const PFS0_ENTRY_BYTES: usize = 0x18;
const HFS0_HEADER_BYTES: usize = 0x10;
const HFS0_ENTRY_BYTES: usize = 0x40;
const XCI_CARD_HEADER_BYTES: usize = 0x200;
const XCI_MAGIC_OFFSET: usize = 0x100;
const XCI_HFS0_OFFSET_FIELD: usize = 0x130;
const XCI_HFS0_HEADER_SIZE_FIELD: usize = 0x138;
const XCI_HFS0_HEADER_HASH_FIELD: usize = 0x140;

/// PFS0/HFS0/XCI parsing or integrity-verification error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageError {
    /// The input is too short to contain the required header.
    TruncatedHeader,
    /// The container magic is not PFS0 or HFS0 as expected.
    InvalidMagic,
    /// The directory count exceeds the configured parser bound.
    EntryLimitExceeded,
    /// The string table exceeds the configured parser bound.
    StringTableLimitExceeded,
    /// Header and directory arithmetic overflowed or exceeded the input.
    DirectoryOutOfBounds,
    /// An entry name offset is outside the string table.
    InvalidNameOffset,
    /// An entry name is not NUL terminated within the table.
    UnterminatedName,
    /// An entry name is not valid UTF-8.
    InvalidNameEncoding,
    /// An entry data range is outside the data section.
    EntryOutOfBounds,
    /// The HFS0 hash region is larger than its file data.
    InvalidHashedRegionSize,
    /// A SHA-256 hash does not match the bytes it covers.
    HashMismatch,
    /// The XCI card header is missing or has invalid magic.
    InvalidXciHeader,
    /// The root HFS0 offset or range is outside the XCI image.
    InvalidXciRootBounds,
    /// The XCI card header and parsed HFS0 disagree about metadata size.
    InvalidXciRootHeaderSize,
    /// The root HFS0 contains more than four game-card partitions.
    InvalidXciPartitionCount,
    /// The root HFS0 contains a partition name not defined for XCI.
    UnknownXciPartition,
    /// The root HFS0 contains the same game-card partition more than once.
    DuplicateXciPartition,
    /// A bounded parser allocation failed.
    AllocationFailed,
}

/// One PFS0 file record borrowing its name and contents from the input bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pfs0Entry<'a> {
    /// UTF-8 filename, without its terminating NUL.
    pub name: &'a str,
    /// Byte offset from the beginning of the PFS0 data section.
    pub data_offset: u64,
    /// File size in bytes.
    pub byte_len: u64,
    data_start: usize,
    data_end: usize,
}

/// Parsed PFS0 directory. File data remains borrowed from the original package.
#[derive(Debug)]
pub struct Pfs0Archive<'a> {
    source: &'a [u8],
    data_start: usize,
    entries: Vec<Pfs0Entry<'a>>,
}

impl<'a> Pfs0Archive<'a> {
    /// Parses the bounded PFS0 directory without copying file contents.
    pub fn parse(source: &'a [u8]) -> Result<Self, PackageError> {
        if source.len() < PFS0_HEADER_BYTES {
            return Err(PackageError::TruncatedHeader);
        }
        if &source[0..4] != b"PFS0" {
            return Err(PackageError::InvalidMagic);
        }

        let count = read_u32(source, 4)? as usize;
        let string_table_len = read_u32(source, 8)? as usize;
        if count > MAX_PFS0_ENTRIES {
            return Err(PackageError::EntryLimitExceeded);
        }
        if string_table_len > MAX_PFS0_STRING_TABLE_BYTES {
            return Err(PackageError::StringTableLimitExceeded);
        }

        let directory_bytes = count.checked_mul(PFS0_ENTRY_BYTES)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        let string_table_start = PFS0_HEADER_BYTES.checked_add(directory_bytes)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        let data_start = string_table_start.checked_add(string_table_len)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        if data_start > source.len() {
            return Err(PackageError::DirectoryOutOfBounds);
        }

        let string_table = &source[string_table_start..data_start];
        let data_len = source.len() - data_start;
        let mut entries = Vec::new();
        entries.try_reserve_exact(count)
            .map_err(|_| PackageError::AllocationFailed)?;

        for index in 0..count {
            let entry_start = PFS0_HEADER_BYTES + index * PFS0_ENTRY_BYTES;
            let data_offset = read_u64(source, entry_start)?;
            let byte_len = read_u64(source, entry_start + 8)?;
            let name_offset = read_u32(source, entry_start + 16)? as usize;

            let name_tail = string_table.get(name_offset..)
                .ok_or(PackageError::InvalidNameOffset)?;
            let name_len = name_tail.iter().position(|byte| *byte == 0)
                .ok_or(PackageError::UnterminatedName)?;
            let name = std::str::from_utf8(&name_tail[..name_len])
                .map_err(|_| PackageError::InvalidNameEncoding)?;

            let data_offset_usize = usize::try_from(data_offset)
                .map_err(|_| PackageError::EntryOutOfBounds)?;
            let byte_len_usize = usize::try_from(byte_len)
                .map_err(|_| PackageError::EntryOutOfBounds)?;
            let data_end_relative = data_offset_usize.checked_add(byte_len_usize)
                .ok_or(PackageError::EntryOutOfBounds)?;
            if data_end_relative > data_len {
                return Err(PackageError::EntryOutOfBounds);
            }
            let entry_data_start = data_start.checked_add(data_offset_usize)
                .ok_or(PackageError::EntryOutOfBounds)?;
            let entry_data_end = data_start.checked_add(data_end_relative)
                .ok_or(PackageError::EntryOutOfBounds)?;

            entries.push(Pfs0Entry {
                name,
                data_offset,
                byte_len,
                data_start: entry_data_start,
                data_end: entry_data_end,
            });
        }

        Ok(Self { source, data_start, entries })
    }

    /// Returns the borrowed directory entries.
    pub fn entries(&self) -> &[Pfs0Entry<'a>] {
        &self.entries
    }

    /// Returns the data-section offset in the source package.
    pub const fn data_section_offset(&self) -> usize {
        self.data_start
    }

    /// Returns a borrowed view of a file's bytes.
    pub fn file_bytes(&self, entry: &Pfs0Entry<'a>) -> Option<&'a [u8]> {
        self.source.get(entry.data_start..entry.data_end)
    }
}

/// One HFS0 file record, including its per-entry SHA-256 metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hfs0Entry<'a> {
    /// UTF-8 filename, without its terminating NUL.
    pub name: &'a str,
    /// Byte offset from the beginning of the HFS0 data section.
    pub data_offset: u64,
    /// File size in bytes.
    pub byte_len: u64,
    /// Number of initial file bytes covered by the declared SHA-256 digest.
    pub hashed_region_size: u32,
    expected_sha256: [u8; 32],
    data_start: usize,
    data_end: usize,
}

/// Parsed HFS0 directory. File data remains borrowed from the original image.
#[derive(Debug)]
pub struct Hfs0Archive<'a> {
    source: &'a [u8],
    data_start: usize,
    entries: Vec<Hfs0Entry<'a>>,
}

impl<'a> Hfs0Archive<'a> {
    /// Parses the bounded HFS0 directory without copying file contents.
    pub fn parse(source: &'a [u8]) -> Result<Self, PackageError> {
        if source.len() < HFS0_HEADER_BYTES {
            return Err(PackageError::TruncatedHeader);
        }
        if &source[0..4] != b"HFS0" {
            return Err(PackageError::InvalidMagic);
        }

        let count = read_u32(source, 4)? as usize;
        let string_table_len = read_u32(source, 8)? as usize;
        if count > MAX_HFS0_ENTRIES {
            return Err(PackageError::EntryLimitExceeded);
        }
        if string_table_len > MAX_HFS0_STRING_TABLE_BYTES {
            return Err(PackageError::StringTableLimitExceeded);
        }

        let directory_bytes = count.checked_mul(HFS0_ENTRY_BYTES)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        let string_table_start = HFS0_HEADER_BYTES.checked_add(directory_bytes)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        let data_start = string_table_start.checked_add(string_table_len)
            .ok_or(PackageError::DirectoryOutOfBounds)?;
        if data_start > source.len() {
            return Err(PackageError::DirectoryOutOfBounds);
        }

        let string_table = &source[string_table_start..data_start];
        let data_len = source.len() - data_start;
        let mut entries = Vec::new();
        entries.try_reserve_exact(count)
            .map_err(|_| PackageError::AllocationFailed)?;

        for index in 0..count {
            let entry_start = HFS0_HEADER_BYTES + index * HFS0_ENTRY_BYTES;
            let data_offset = read_u64(source, entry_start)?;
            let byte_len = read_u64(source, entry_start + 8)?;
            let name_offset = read_u32(source, entry_start + 16)? as usize;
            let hashed_region_size = read_u32(source, entry_start + 20)?;
            let hash_start = entry_start + 0x20;
            let hash_end = hash_start + 0x20;
            let expected_sha256: [u8; 32] = source
                .get(hash_start..hash_end)
                .ok_or(PackageError::DirectoryOutOfBounds)?
                .try_into()
                .map_err(|_| PackageError::DirectoryOutOfBounds)?;

            let name_tail = string_table.get(name_offset..)
                .ok_or(PackageError::InvalidNameOffset)?;
            let name_len = name_tail.iter().position(|byte| *byte == 0)
                .ok_or(PackageError::UnterminatedName)?;
            let name = std::str::from_utf8(&name_tail[..name_len])
                .map_err(|_| PackageError::InvalidNameEncoding)?;

            let data_offset_usize = usize::try_from(data_offset)
                .map_err(|_| PackageError::EntryOutOfBounds)?;
            let byte_len_usize = usize::try_from(byte_len)
                .map_err(|_| PackageError::EntryOutOfBounds)?;
            let data_end_relative = data_offset_usize.checked_add(byte_len_usize)
                .ok_or(PackageError::EntryOutOfBounds)?;
            if data_end_relative > data_len {
                return Err(PackageError::EntryOutOfBounds);
            }
            if u64::from(hashed_region_size) > byte_len {
                return Err(PackageError::InvalidHashedRegionSize);
            }

            let entry_data_start = data_start.checked_add(data_offset_usize)
                .ok_or(PackageError::EntryOutOfBounds)?;
            let entry_data_end = data_start.checked_add(data_end_relative)
                .ok_or(PackageError::EntryOutOfBounds)?;

            entries.push(Hfs0Entry {
                name,
                data_offset,
                byte_len,
                hashed_region_size,
                expected_sha256,
                data_start: entry_data_start,
                data_end: entry_data_end,
            });
        }

        Ok(Self { source, data_start, entries })
    }

    /// Returns the borrowed directory entries.
    pub fn entries(&self) -> &[Hfs0Entry<'a>] {
        &self.entries
    }

    /// Returns the size of the HFS0 metadata header, through the string table.
    pub const fn header_size(&self) -> usize {
        self.data_start
    }

    /// Returns the data-section offset in the source archive.
    pub const fn data_section_offset(&self) -> usize {
        self.data_start
    }

    /// Returns a borrowed view of a file's bytes.
    pub fn file_bytes(&self, entry: &Hfs0Entry<'a>) -> Option<&'a [u8]> {
        self.source.get(entry.data_start..entry.data_end)
    }

    /// Verifies the declared SHA-256 hash over this entry's hashed region.
    pub fn verify_entry_hash(&self, entry: &Hfs0Entry<'a>) -> Result<(), PackageError> {
        let bytes = self.file_bytes(entry).ok_or(PackageError::EntryOutOfBounds)?;
        let hashed_len = usize::try_from(entry.hashed_region_size)
            .map_err(|_| PackageError::InvalidHashedRegionSize)?;
        let digest: [u8; 32] = Sha256::digest(&bytes[..hashed_len]).into();
        if digest != entry.expected_sha256 {
            return Err(PackageError::HashMismatch);
        }
        Ok(())
    }

    /// Verifies every entry's declared SHA-256 hash.
    pub fn verify_all_entry_hashes(&self) -> Result<(), PackageError> {
        for entry in &self.entries {
            self.verify_entry_hash(entry)?;
        }
        Ok(())
    }

    /// Returns the HFS0 metadata bytes, excluding file data.
    pub fn header_bytes(&self) -> &'a [u8] {
        &self.source[..self.data_start]
    }
}

/// Parsed XCI card image with a validated root HFS0 metadata hash.
#[derive(Debug)]
pub struct XciImage<'a> {
    source: &'a [u8],
    root_hfs0_offset: usize,
    root_hfs0_header_size: usize,
    root: Hfs0Archive<'a>,
}

impl<'a> XciImage<'a> {
    /// Parses XCI layout, validates the root header hash, and validates root
    /// partition-entry hashes. The RSA signature is exposed but not verified.
    pub fn parse(source: &'a [u8]) -> Result<Self, PackageError> {
        if source.len() < XCI_CARD_HEADER_BYTES {
            return Err(PackageError::TruncatedHeader);
        }
        if source.get(XCI_MAGIC_OFFSET..XCI_MAGIC_OFFSET + 4) != Some(b"HEAD") {
            return Err(PackageError::InvalidXciHeader);
        }

        let root_offset = usize::try_from(read_u64(source, XCI_HFS0_OFFSET_FIELD)?)
            .map_err(|_| PackageError::InvalidXciRootBounds)?;
        let root_header_size = usize::try_from(
            read_u64(source, XCI_HFS0_HEADER_SIZE_FIELD)?
        ).map_err(|_| PackageError::InvalidXciRootBounds)?;

        if root_offset < XCI_CARD_HEADER_BYTES || root_header_size < HFS0_HEADER_BYTES {
            return Err(PackageError::InvalidXciRootBounds);
        }
        let root_source = source.get(root_offset..)
            .ok_or(PackageError::InvalidXciRootBounds)?;
        let root = Hfs0Archive::parse(root_source)?;
        if root.header_size() != root_header_size {
            return Err(PackageError::InvalidXciRootHeaderSize);
        }

        let expected_hash: [u8; 32] = source
            .get(XCI_HFS0_HEADER_HASH_FIELD..XCI_HFS0_HEADER_HASH_FIELD + 0x20)
            .ok_or(PackageError::TruncatedHeader)?
            .try_into()
            .map_err(|_| PackageError::TruncatedHeader)?;
        let actual_hash: [u8; 32] = Sha256::digest(root.header_bytes()).into();
        if actual_hash != expected_hash {
            return Err(PackageError::HashMismatch);
        }

        if root.entries().len() > 4 {
            return Err(PackageError::InvalidXciPartitionCount);
        }
        for (index, entry) in root.entries().iter().enumerate() {
            if !matches!(entry.name, "update" | "normal" | "secure" | "logo") {
                return Err(PackageError::UnknownXciPartition);
            }
            if root.entries()[..index].iter().any(|previous| previous.name == entry.name) {
                return Err(PackageError::DuplicateXciPartition);
            }
        }
        root.verify_all_entry_hashes()?;

        Ok(Self {
            source,
            root_hfs0_offset: root_offset,
            root_hfs0_header_size: root_header_size,
            root,
        })
    }

    /// Returns the raw 0x100-byte card-header signature.
    ///
    /// This parser does not authenticate the signature; callers must not treat
    /// the image as publisher-authenticated based on this structural parse.
    pub fn card_header_signature(&self) -> &'a [u8] {
        &self.source[..0x100]
    }

    /// Returns the absolute byte offset of the root HFS0 metadata.
    pub const fn root_hfs0_offset(&self) -> usize {
        self.root_hfs0_offset
    }

    /// Returns the declared and validated root HFS0 metadata size.
    pub const fn root_hfs0_header_size(&self) -> usize {
        self.root_hfs0_header_size
    }

    /// Returns the root HFS0 partition records.
    pub fn partitions(&self) -> &[Hfs0Entry<'a>] {
        self.root.entries()
    }

    /// Opens one named game-card partition as a borrowed HFS0 archive.
    pub fn open_partition(&self, name: &str) -> Result<Option<Hfs0Archive<'a>>, PackageError> {
        let Some(entry) = self.root.entries().iter().find(|entry| entry.name == name) else {
            return Ok(None);
        };
        let bytes = self.root.file_bytes(entry).ok_or(PackageError::EntryOutOfBounds)?;
        Ok(Some(Hfs0Archive::parse(bytes)?))
    }

    /// Verifies all file hashes in a named partition.
    pub fn verify_partition_files(&self, name: &str) -> Result<bool, PackageError> {
        let Some(partition) = self.open_partition(name)? else {
            return Ok(false);
        };
        partition.verify_all_entry_hashes()?;
        Ok(true)
    }
}

fn read_u32(source: &[u8], offset: usize) -> Result<u32, PackageError> {
    let end = offset.checked_add(4).ok_or(PackageError::DirectoryOutOfBounds)?;
    let bytes = source.get(offset..end).ok_or(PackageError::DirectoryOutOfBounds)?;
    let raw: [u8; 4] = bytes.try_into().map_err(|_| PackageError::DirectoryOutOfBounds)?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(source: &[u8], offset: usize) -> Result<u64, PackageError> {
    let end = offset.checked_add(8).ok_or(PackageError::DirectoryOutOfBounds)?;
    let bytes = source.get(offset..end).ok_or(PackageError::DirectoryOutOfBounds)?;
    let raw: [u8; 8] = bytes.try_into().map_err(|_| PackageError::DirectoryOutOfBounds)?;
    Ok(u64::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pfs0_fixture() -> Vec<u8> {
        let mut data = vec![0u8; PFS0_HEADER_BYTES + PFS0_ENTRY_BYTES + 9 + 3];
        data[0..4].copy_from_slice(b"PFS0");
        data[4..8].copy_from_slice(&1u32.to_le_bytes());
        data[8..12].copy_from_slice(&9u32.to_le_bytes());
        let entry = PFS0_HEADER_BYTES;
        data[entry..entry + 8].copy_from_slice(&0u64.to_le_bytes());
        data[entry + 8..entry + 16].copy_from_slice(&3u64.to_le_bytes());
        data[entry + 16..entry + 20].copy_from_slice(&0u32.to_le_bytes());
        let names = PFS0_HEADER_BYTES + PFS0_ENTRY_BYTES;
        data[names..names + 9].copy_from_slice(b"main.nso\0");
        data[names + 9..].copy_from_slice(b"NSO");
        data
    }

    fn hfs0_fixture(name: &str, file_data: &[u8], hashed_len: usize) -> Vec<u8> {
        let name_bytes = name.as_bytes();
        let string_table_len = name_bytes.len() + 1;
        let header_len = HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES + string_table_len;
        let mut data = vec![0u8; header_len + file_data.len()];
        data[0..4].copy_from_slice(b"HFS0");
        data[4..8].copy_from_slice(&1u32.to_le_bytes());
        data[8..12].copy_from_slice(&(string_table_len as u32).to_le_bytes());

        let entry = HFS0_HEADER_BYTES;
        data[entry..entry + 8].copy_from_slice(&0u64.to_le_bytes());
        data[entry + 8..entry + 16]
            .copy_from_slice(&(file_data.len() as u64).to_le_bytes());
        data[entry + 16..entry + 20].copy_from_slice(&0u32.to_le_bytes());
        data[entry + 20..entry + 24]
            .copy_from_slice(&(hashed_len as u32).to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&file_data[..hashed_len]).into();
        data[entry + 0x20..entry + 0x40].copy_from_slice(&digest);

        let names = HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES;
        data[names..names + name_bytes.len()].copy_from_slice(name_bytes);
        data[names + name_bytes.len()] = 0;
        data[header_len..].copy_from_slice(file_data);
        data
    }

    fn xci_fixture() -> Vec<u8> {
        let child = hfs0_fixture("program.nca", b"NCA-CONTENT", 3);
        let child_header_len = HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES + "program.nca".len() + 1;
        let root = hfs0_fixture("secure", &child, child_header_len);
        let root_header_len = HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES + "secure".len() + 1;
        let root_offset = 0x1_0000usize;
        let mut xci = vec![0u8; root_offset + root.len()];
        xci[XCI_MAGIC_OFFSET..XCI_MAGIC_OFFSET + 4].copy_from_slice(b"HEAD");
        xci[XCI_HFS0_OFFSET_FIELD..XCI_HFS0_OFFSET_FIELD + 8]
            .copy_from_slice(&(root_offset as u64).to_le_bytes());
        xci[XCI_HFS0_HEADER_SIZE_FIELD..XCI_HFS0_HEADER_SIZE_FIELD + 8]
            .copy_from_slice(&(root_header_len as u64).to_le_bytes());
        let root_hash: [u8; 32] = Sha256::digest(&root[..root_header_len]).into();
        xci[XCI_HFS0_HEADER_HASH_FIELD..XCI_HFS0_HEADER_HASH_FIELD + 0x20]
            .copy_from_slice(&root_hash);
        xci[root_offset..].copy_from_slice(&root);
        xci
    }

    #[test]
    fn parses_directory_and_borrows_file_content() {
        let fixture = pfs0_fixture();
        let parsed = match Pfs0Archive::parse(&fixture) {
            Ok(parsed) => parsed,
            Err(error) => panic!("PFS0 fixture failed to parse: {error:?}"),
        };
        assert_eq!(parsed.entries().len(), 1);
        assert_eq!(parsed.entries()[0].name, "main.nso");
        assert_eq!(parsed.file_bytes(&parsed.entries()[0]), Some(&b"NSO"[..]));
    }

    #[test]
    fn rejects_wrong_pfs0_magic() {
        let mut fixture = pfs0_fixture();
        fixture[0] = b'X';
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::InvalidMagic));
    }

    #[test]
    fn rejects_pfs0_entry_outside_the_container() {
        let mut fixture = pfs0_fixture();
        let entry = PFS0_HEADER_BYTES;
        fixture[entry..entry + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::EntryOutOfBounds));
    }

    #[test]
    fn rejects_unterminated_pfs0_names() {
        let mut fixture = pfs0_fixture();
        let name = PFS0_HEADER_BYTES + PFS0_ENTRY_BYTES;
        fixture[name + 8] = b'x';
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::UnterminatedName));
    }

    #[test]
    fn parses_hfs0_and_verifies_file_hash() {
        let fixture = hfs0_fixture("secure.nca", b"NCA-DATA", 3);
        let parsed = Hfs0Archive::parse(&fixture);
        assert!(parsed.is_ok());
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(error) => panic!("HFS0 fixture failed to parse: {error:?}"),
        };
        assert_eq!(parsed.entries()[0].name, "secure.nca");
        assert!(parsed.verify_all_entry_hashes().is_ok());
        assert_eq!(parsed.file_bytes(&parsed.entries()[0]), Some(&b"NCA-DATA"[..]));
    }

    #[test]
    fn rejects_hfs0_hashed_region_larger_than_file() {
        let mut fixture = hfs0_fixture("file.nca", b"abc", 2);
        let entry = HFS0_HEADER_BYTES;
        fixture[entry + 20..entry + 24].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(
            Hfs0Archive::parse(&fixture).err(),
            Some(PackageError::InvalidHashedRegionSize)
        );
    }

    #[test]
    fn detects_hfs0_file_hash_mismatch() {
        let mut fixture = hfs0_fixture("file.nca", b"abc", 3);
        let parsed_before = Hfs0Archive::parse(&fixture);
        assert!(parsed_before.is_ok());
        let data_start = match parsed_before {
            Ok(parsed) => parsed.data_section_offset(),
            Err(error) => panic!("HFS0 fixture failed to parse: {error:?}"),
        };
        fixture[data_start] ^= 0xff;
        let parsed_after = Hfs0Archive::parse(&fixture);
        assert!(parsed_after.is_ok());
        let parsed_after = match parsed_after {
            Ok(parsed) => parsed,
            Err(error) => panic!("Mutated HFS0 fixture failed structurally: {error:?}"),
        };
        assert_eq!(parsed_after.verify_all_entry_hashes(), Err(PackageError::HashMismatch));
    }

    #[test]
    fn parses_xci_root_and_nested_secure_partition() {
        let fixture = xci_fixture();
        let xci = XciImage::parse(&fixture);
        assert!(xci.is_ok());
        let xci = match xci {
            Ok(xci) => xci,
            Err(error) => panic!("XCI fixture failed to parse: {error:?}"),
        };
        assert_eq!(xci.partitions().len(), 1);
        assert_eq!(xci.partitions()[0].name, "secure");
        assert_eq!(xci.root_hfs0_offset(), 0x1_0000);
        assert!(xci.verify_partition_files("secure").is_ok());
    }

    #[test]
    fn detects_xci_root_header_hash_mismatch() {
        let mut fixture = xci_fixture();
        fixture[XCI_HFS0_HEADER_HASH_FIELD] ^= 0xff;
        assert_eq!(XciImage::parse(&fixture).err(), Some(PackageError::HashMismatch));
    }

    #[test]
    fn rejects_unknown_xci_partition_names() {
        let mut fixture = xci_fixture();
        let root_offset = 0x1_0000;
        let name_offset = root_offset + HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES;
        fixture[name_offset..name_offset + 6].copy_from_slice(b"other\0");
        let root_header_len = HFS0_HEADER_BYTES + HFS0_ENTRY_BYTES + 7;
        let root_hash: [u8; 32] =
            Sha256::digest(&fixture[root_offset..root_offset + root_header_len]).into();
        fixture[XCI_HFS0_HEADER_HASH_FIELD..XCI_HFS0_HEADER_HASH_FIELD + 0x20]
            .copy_from_slice(&root_hash);
        assert_eq!(XciImage::parse(&fixture).err(), Some(PackageError::UnknownXciPartition));
    }
}
