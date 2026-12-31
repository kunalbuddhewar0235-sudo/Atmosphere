//! Random-access PFS0 view over the secure HFS0 partition of an XCI.
//!
//! The generated PFS0 header/table/string table contains metadata only. Data
//! reads are translated to the original XCI secure-entry byte ranges, avoiding
//! a copy of the package or its NCA payloads.

use super::{
    xci::{XciError, XciReader},
    ReadAt,
    SourceReadError,
};

const PFS0_HEADER_BYTES: usize = 0x10;
const PFS0_ENTRY_BYTES: usize = 0x18;
const MAXIMUM_PFS0_ENTRIES: usize = 0x1_0000;
const MAXIMUM_PFS0_STRING_TABLE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum XciSecurePackageSourceError {
    Xci(XciError),
    TooManyEntries,
    StringTableTooLarge,
    LengthOverflow,
    AllocationFailure,
}

#[derive(Clone, Copy, Debug)]
struct DataRange {
    logical_offset: u64,
    absolute_offset: u64,
    size: u64,
}

/// A PFS0-compatible logical package whose entry data is backed by one XCI.
pub struct XciSecurePackageSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    metadata: Vec<u8>,
    data_ranges: Vec<DataRange>,
    data_region_size: u64,
    virtual_len: u64,
}

impl<'a> XciSecurePackageSource<'a> {
    pub fn new(source: &'a dyn ReadAt) -> Result<Self, XciSecurePackageSourceError> {
        if !source.is_stable() {
            return Err(XciSecurePackageSourceError::Xci(XciError::SourceChanged));
        }
        let source_len = source.len();
        let inspection = XciReader::parse(source)
            .map_err(XciSecurePackageSourceError::Xci)?;

        let entry_count = inspection.secure_entries.len();
        if entry_count > MAXIMUM_PFS0_ENTRIES {
            return Err(XciSecurePackageSourceError::TooManyEntries);
        }

        let mut string_table_size = 0usize;
        let mut data_region_size = 0u64;
        for entry in &inspection.secure_entries {
            string_table_size = string_table_size
                .checked_add(entry.name.len())
                .and_then(|value| value.checked_add(1))
                .ok_or(XciSecurePackageSourceError::LengthOverflow)?;
            data_region_size = data_region_size
                .checked_add(entry.size)
                .ok_or(XciSecurePackageSourceError::LengthOverflow)?;
        }
        if string_table_size > MAXIMUM_PFS0_STRING_TABLE_BYTES
            || string_table_size > u32::MAX as usize
        {
            return Err(XciSecurePackageSourceError::StringTableTooLarge);
        }

        let entry_table_size = entry_count
            .checked_mul(PFS0_ENTRY_BYTES)
            .ok_or(XciSecurePackageSourceError::LengthOverflow)?;
        let metadata_len = PFS0_HEADER_BYTES
            .checked_add(entry_table_size)
            .and_then(|value| value.checked_add(string_table_size))
            .ok_or(XciSecurePackageSourceError::LengthOverflow)?;
        let metadata_len_u64 = u64::try_from(metadata_len)
            .map_err(|_| XciSecurePackageSourceError::LengthOverflow)?;
        let virtual_len = metadata_len_u64
            .checked_add(data_region_size)
            .ok_or(XciSecurePackageSourceError::LengthOverflow)?;

        let mut metadata = Vec::new();
        metadata.try_reserve_exact(metadata_len)
            .map_err(|_| XciSecurePackageSourceError::AllocationFailure)?;
        metadata.resize(metadata_len, 0);
        metadata[..4].copy_from_slice(b"PFS0");
        metadata[4..8].copy_from_slice(&(entry_count as u32).to_le_bytes());
        metadata[8..12].copy_from_slice(&(string_table_size as u32).to_le_bytes());

        let mut data_ranges = Vec::new();
        data_ranges.try_reserve_exact(entry_count)
            .map_err(|_| XciSecurePackageSourceError::AllocationFailure)?;

        let table_start = PFS0_HEADER_BYTES;
        let strings_start = PFS0_HEADER_BYTES + entry_table_size;
        let mut string_offset = 0usize;
        let mut logical_offset = 0u64;
        for (index, entry) in inspection.secure_entries.iter().enumerate() {
            let record_start = table_start + index * PFS0_ENTRY_BYTES;
            let record = &mut metadata[record_start..record_start + PFS0_ENTRY_BYTES];
            record[..8].copy_from_slice(&logical_offset.to_le_bytes());
            record[8..16].copy_from_slice(&entry.size.to_le_bytes());
            let name_offset = u32::try_from(string_offset)
                .map_err(|_| XciSecurePackageSourceError::StringTableTooLarge)?;
            record[16..20].copy_from_slice(&name_offset.to_le_bytes());
            record[20..24].copy_from_slice(&0u32.to_le_bytes());

            let name_end = strings_start + string_offset + entry.name.len();
            metadata[strings_start + string_offset..name_end]
                .copy_from_slice(entry.name.as_bytes());
            metadata[name_end] = 0;
            string_offset += entry.name.len() + 1;

            data_ranges.push(DataRange {
                logical_offset,
                absolute_offset: entry.absolute_offset,
                size: entry.size,
            });
            logical_offset = logical_offset
                .checked_add(entry.size)
                .ok_or(XciSecurePackageSourceError::LengthOverflow)?;
        }

        if logical_offset != data_region_size
            || string_offset != string_table_size
            || !source.is_stable()
            || source.len() != source_len
        {
            return Err(XciSecurePackageSourceError::Xci(XciError::SourceChanged));
        }

        Ok(Self {
            source,
            source_len,
            metadata,
            data_ranges,
            data_region_size,
            virtual_len,
        })
    }

    pub fn data_region_offset(&self) -> u64 {
        self.metadata.len() as u64
    }

    pub fn data_region_size(&self) -> u64 {
        self.data_region_size
    }

    fn is_source_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_virtual_data(
        &self,
        mut data_offset: u64,
        output: &mut [u8],
    ) -> Result<(), SourceReadError> {
        let mut written = 0usize;
        while written < output.len() {
            // HFS0 entries are laid out contiguously in the synthetic PFS0
            // data region. Binary search avoids an O(entry_count) scan for
            // every 1 MiB NCA streaming read on large game cards.
            let range_index = self.data_ranges.partition_point(|range| {
                range.logical_offset + range.size <= data_offset
            });
            let range = self.data_ranges.get(range_index)
                .filter(|range| {
                    range.size != 0
                        && data_offset >= range.logical_offset
                        && data_offset - range.logical_offset < range.size
                })
                .ok_or(SourceReadError::OutOfBounds)?;

            let relative_offset = data_offset - range.logical_offset;
            let remaining_in_entry = range.size - relative_offset;
            let amount = (output.len() - written).min(
                usize::try_from(remaining_in_entry).unwrap_or(usize::MAX),
            );
            let absolute_offset = range.absolute_offset
                .checked_add(relative_offset)
                .ok_or(SourceReadError::OutOfBounds)?;
            self.source.read_exact_at(
                absolute_offset,
                &mut output[written..written + amount],
                self.source_len,
            )?;
            data_offset = data_offset
                .checked_add(amount as u64)
                .ok_or(SourceReadError::OutOfBounds)?;
            written += amount;
        }
        Ok(())
    }
}

impl ReadAt for XciSecurePackageSource<'_> {
    fn len(&self) -> u64 {
        if self.is_source_stable() { self.virtual_len } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.is_source_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        if !self.is_source_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len())
            .map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.virtual_len || requested > self.virtual_len - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        if output.is_empty() {
            return Ok(());
        }

        let metadata_len = self.metadata.len() as u64;
        let mut cursor = offset;
        let mut written = 0usize;
        if cursor < metadata_len {
            let metadata_offset = usize::try_from(cursor)
                .map_err(|_| SourceReadError::OutOfBounds)?;
            let amount = output.len().min(self.metadata.len() - metadata_offset);
            output[..amount].copy_from_slice(
                &self.metadata[metadata_offset..metadata_offset + amount],
            );
            cursor += amount as u64;
            written += amount;
        }

        if written < output.len() {
            let data_offset = cursor.checked_sub(metadata_len)
                .ok_or(SourceReadError::OutOfBounds)?;
            self.read_virtual_data(data_offset, &mut output[written..])?;
        }

        if !self.is_source_stable() {
            return Err(SourceReadError::SourceChanged);
        }
        Ok(())
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.virtual_len {
            return Err(SourceReadError::SourceChanged);
        }
        self.read_at(offset, output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{pfs0::Pfs0Archive, SliceSource};
    use crate::sha256::digest;

    fn make_hfs0(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut table = Vec::new();
        let mut data = Vec::new();
        for (name, bytes) in entries {
            let name_offset = strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
            table.extend_from_slice(&(data.len() as u64).to_le_bytes());
            table.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            table.extend_from_slice(&name_offset.to_le_bytes());
            table.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            table.extend_from_slice(&[0u8; 8]);
            table.extend_from_slice(&digest(bytes));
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
        use super::super::xci::{
            CARD_HEADER_OFFSET, CARD_HEADER_SIZE, EXPECTED_ROOT_HFS0_OFFSET, GAMECARD_PAGE_SIZE,
        };
        let root = make_hfs0(&[("secure", secure_partition)]);
        let root_header_size = (PFS0_HEADER_BYTES + 64 + "secure".len() + 1) as u64;
        let root_hash = digest(&root[..root_header_size as usize]);
        let mut image = vec![0u8; EXPECTED_ROOT_HFS0_OFFSET as usize + root.len()];
        let card = &mut image[
            CARD_HEADER_OFFSET as usize
                ..CARD_HEADER_OFFSET as usize + CARD_HEADER_SIZE
        ];
        card[0x100..0x104].copy_from_slice(b"HEAD");
        card[0x110..0x118].copy_from_slice(b"RUSTXCI1");
        card[0x130..0x138].copy_from_slice(
            &(EXPECTED_ROOT_HFS0_OFFSET / GAMECARD_PAGE_SIZE).to_le_bytes(),
        );
        card[0x138..0x140].copy_from_slice(&root_header_size.to_le_bytes());
        card[0x140..0x160].copy_from_slice(&root_hash);
        image[EXPECTED_ROOT_HFS0_OFFSET as usize..].copy_from_slice(&root);
        image
    }

    #[test]
    fn presents_secure_hfs0_entries_as_bounded_pfs0_views() {
        let secure = make_hfs0(&[
            ("00112233445566778899aabbccddeeff.nca", b"abc"),
            ("readme.txt", b"defghi"),
        ]);
        let image = make_xci(&secure);
        let xci = SliceSource::new(&image);
        let package_source = XciSecurePackageSource::new(&xci).unwrap();
        let package = Pfs0Archive::parse(&package_source).unwrap();

        assert_eq!(package.entries().len(), 2);
        assert_eq!(package.find_entry("readme.txt").unwrap().size, 6);
        assert_eq!(package.read_entry("readme.txt", 16).unwrap(), b"defghi");

        let mut crossing = [0u8; 5];
        let offset = package_source.data_region_offset() + 2;
        package_source.read_exact_at(offset, &mut crossing, package_source.len()).unwrap();
        assert_eq!(&crossing, b"cdefg");
    }

    #[test]
    fn rejects_invalid_xci_before_publishing_virtual_metadata() {
        let source = SliceSource::new(b"not an XCI image");
        assert!(matches!(
            XciSecurePackageSource::new(&source),
            Err(XciSecurePackageSourceError::Xci(_))
        ));
    }
}
