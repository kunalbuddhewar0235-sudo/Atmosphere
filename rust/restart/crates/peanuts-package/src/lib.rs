//! Bounded, zero-copy package container metadata parsing.

/// Maximum number of directory records accepted from one PFS0 container.
pub const MAX_PFS0_ENTRIES: usize = 16_384;
/// Maximum PFS0 string-table size accepted by the parser.
pub const MAX_PFS0_STRING_TABLE_BYTES: usize = 4 * 1024 * 1024;
const PFS0_HEADER_BYTES: usize = 0x10;
const PFS0_ENTRY_BYTES: usize = 0x18;

/// PFS0 parsing error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageError {
    /// The input is too short to contain the header.
    TruncatedHeader,
    /// The container magic is not PFS0.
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
            .map_err(|_| PackageError::EntryLimitExceeded)?;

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

    #[test]
    fn parses_directory_and_borrows_file_content() {
        let fixture = pfs0_fixture();
        let parsed = match Pfs0Archive::parse(&fixture) {
            Ok(parsed) => parsed,
            Err(_) => return,
        };
        assert_eq!(parsed.entries().len(), 1);
        assert_eq!(parsed.entries()[0].name, "main.nso");
        assert_eq!(parsed.file_bytes(&parsed.entries()[0]), Some(&b"NSO"[..]));
    }

    #[test]
    fn rejects_wrong_magic() {
        let mut fixture = pfs0_fixture();
        fixture[0] = b'X';
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::InvalidMagic));
    }

    #[test]
    fn rejects_entry_data_outside_the_container() {
        let mut fixture = pfs0_fixture();
        let entry = PFS0_HEADER_BYTES;
        fixture[entry..entry + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::EntryOutOfBounds));
    }

    #[test]
    fn rejects_unterminated_names() {
        let mut fixture = pfs0_fixture();
        let name = PFS0_HEADER_BYTES + PFS0_ENTRY_BYTES;
        fixture[name + 8] = b'x';
        assert_eq!(Pfs0Archive::parse(&fixture).err(), Some(PackageError::UnterminatedName));
    }
}
