//! Stable C ABI for read-only Android package descriptor inspection.
//!
//! The Android document-provider layer owns the descriptor. Rust duplicates
//! the descriptor, validates regular-file/seekable semantics, and runs the
//! same PFS0/XCI ReadAt parsers used by host tests. All returned strings are
//! bounded UTF-8 byte spans; no caller-owned descriptor is closed or sought.

use super::pfs0::{Pfs0Archive, Pfs0Error};
use super::xci::{XciInspection, XciReader};
use super::FileSource;

pub const PACKAGE_FORMAT_NONE: u32 = 0;
pub const PACKAGE_FORMAT_PFS0: u32 = 1;
pub const PACKAGE_FORMAT_XCI: u32 = 2;
pub const PACKAGE_FFI_NAME_BYTES: usize = 256;
pub const PACKAGE_FFI_MAX_ENTRIES: usize = 64;

/// Result codes returned by peanuts_package_inspect_fd.
pub const PACKAGE_FFI_SUCCESS: i32 = 0;
pub const PACKAGE_FFI_INVALID_ARGUMENT: i32 = 1;
pub const PACKAGE_FFI_INVALID_DESCRIPTOR: i32 = 2;
pub const PACKAGE_FFI_READ_FAILED: i32 = 3;
pub const PACKAGE_FFI_UNSUPPORTED_FORMAT: i32 = 4;
pub const PACKAGE_FFI_PFS0_PARSE_FAILED: i32 = 5;
pub const PACKAGE_FFI_XCI_PARSE_FAILED: i32 = 6;
pub const PACKAGE_FFI_ENTRY_NAME_TOO_LONG: i32 = 7;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PeanutsPackageEntryFfi {
    pub name: [u8; PACKAGE_FFI_NAME_BYTES],
    pub name_length: u32,
    pub reserved: u32,
    pub offset: u64,
    pub size: u64,
    pub hashed_size: u32,
    pub reserved2: u32,
}

impl Default for PeanutsPackageEntryFfi {
    fn default() -> Self {
        Self {
            name: [0; PACKAGE_FFI_NAME_BYTES],
            name_length: 0,
            reserved: 0,
            offset: 0,
            size: 0,
            hashed_size: 0,
            reserved2: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PeanutsPackageInspectionFfi {
    pub format: u32,
    pub error_code: u32,
    pub source_size: u64,
    /// PFS0 entry count. Zero for XCI.
    pub entry_count: u32,
    pub nca_count: u32,
    pub entries_written: u32,
    pub entries_truncated: u32,
    pub data_region_offset: u64,
    pub data_region_size: u64,
    pub package_id: [u8; 8],
    pub root_hfs0_offset: u64,
    pub root_hfs0_header_size: u64,
    pub root_header_hash_verified: u32,
    pub root_partition_count: u32,
    pub root_partition_hashes_verified: u32,
    pub root_partition_hash_bytes_verified: u64,
    pub secure_entry_count: u32,
    pub secure_nca_count: u32,
    pub secure_entry_hashes_verified: u32,
    pub secure_entries_written: u32,
    pub secure_entries_truncated: u32,
    pub secure_hash_bytes_verified: u64,
}

impl Default for PeanutsPackageInspectionFfi {
    fn default() -> Self {
        Self {
            format: PACKAGE_FORMAT_NONE,
            error_code: 0,
            source_size: 0,
            entry_count: 0,
            nca_count: 0,
            entries_written: 0,
            entries_truncated: 0,
            data_region_offset: 0,
            data_region_size: 0,
            package_id: [0; 8],
            root_hfs0_offset: 0,
            root_hfs0_header_size: 0,
            root_header_hash_verified: 0,
            root_partition_count: 0,
            root_partition_hashes_verified: 0,
            root_partition_hash_bytes_verified: 0,
            secure_entry_count: 0,
            secure_nca_count: 0,
            secure_entry_hashes_verified: 0,
            secure_entries_written: 0,
            secure_entries_truncated: 0,
            secure_hash_bytes_verified: 0,
        }
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<PeanutsPackageEntryFfi>() == 288
        && core::mem::size_of::<PeanutsPackageInspectionFfi>() == 128
        && PACKAGE_FFI_NAME_BYTES == 256
        && PACKAGE_FFI_MAX_ENTRIES == 64
        && PACKAGE_FORMAT_PFS0 == 1
        && PACKAGE_FORMAT_XCI == 2
}

/// Copy one already-validated UTF-8 entry name into the caller's bounded
/// record. The caller decides how many records to expose to its UI.
unsafe fn write_entry(
    output: *mut PeanutsPackageEntryFfi,
    index: usize,
    name: &str,
    offset: u64,
    size: u64,
    hashed_size: u32,
) -> Result<(), i32> {
    let name_bytes = name.as_bytes();
    if name_bytes.len() > PACKAGE_FFI_NAME_BYTES {
        return Err(PACKAGE_FFI_ENTRY_NAME_TOO_LONG);
    }
    if output.is_null() {
        return Err(PACKAGE_FFI_INVALID_ARGUMENT);
    }
    let mut record = PeanutsPackageEntryFfi::default();
    record.name[..name_bytes.len()].copy_from_slice(name_bytes);
    record.name_length = u32::try_from(name_bytes.len())
        .map_err(|_| PACKAGE_FFI_ENTRY_NAME_TOO_LONG)?;
    record.offset = offset;
    record.size = size;
    record.hashed_size = hashed_size;
    // SAFETY: the ABI caller supplied a non-null array with capacity >= index+1.
    unsafe { output.add(index).write(record) };
    Ok(())
}

fn pfs0_error_code(error: &Pfs0Error) -> u32 {
    match error {
        Pfs0Error::SourceChanged => 1,
        Pfs0Error::HeaderTooSmall => 2,
        Pfs0Error::HeaderReadFailed => 3,
        Pfs0Error::InvalidMagic => 4,
        Pfs0Error::EntryCountOutOfRange => 5,
        Pfs0Error::StringTableTooLarge => 6,
        Pfs0Error::MetadataOutOfBounds => 7,
        Pfs0Error::EntryTableReadFailed => 8,
        Pfs0Error::StringTableReadFailed => 9,
        Pfs0Error::InvalidNameOffset => 10,
        Pfs0Error::UnterminatedName => 11,
        Pfs0Error::EmptyName => 12,
        Pfs0Error::InvalidName => 13,
        Pfs0Error::DuplicateName => 14,
        Pfs0Error::FileRangeOutOfBounds => 15,
        Pfs0Error::OverlappingFileRanges => 16,
        Pfs0Error::EntryNotFound => 17,
        Pfs0Error::FileTooLarge => 18,
        Pfs0Error::FileReadFailed => 19,
        Pfs0Error::AllocationFailure => 20,
        Pfs0Error::InvalidChunkSize => 21,
        Pfs0Error::VisitorRejected => 22,
    }
}

fn fill_pfs0(
    source: &FileSource,
    archive: &Pfs0Archive<'_>,
    output: &mut PeanutsPackageInspectionFfi,
    entries: *mut PeanutsPackageEntryFfi,
    capacity: usize,
) -> Result<(), i32> {
    output.format = PACKAGE_FORMAT_PFS0;
    output.source_size = source.len();
    output.entry_count = u32::try_from(archive.entries().len())
        .map_err(|_| PACKAGE_FFI_PFS0_PARSE_FAILED)?;
    output.data_region_offset = archive.data_region_offset();
    output.data_region_size = archive.data_region_size();
    output.nca_count = u32::try_from(
        archive.entries().iter().filter(|entry| entry.name.ends_with(".nca")).count()
    ).map_err(|_| PACKAGE_FFI_PFS0_PARSE_FAILED)?;

    let count = archive.entries().len().min(capacity);
    for (index, entry) in archive.entries().iter().take(count).enumerate() {
        // SAFETY: caller capacity has been checked against the output pointer.
        unsafe {
            write_entry(entries, index, &entry.name, entry.offset, entry.size, 0)?;
        }
    }
    output.entries_written = u32::try_from(count)
        .map_err(|_| PACKAGE_FFI_INVALID_ARGUMENT)?;
    output.entries_truncated = u32::from(archive.entries().len() > count);
    Ok(())
}

fn fill_xci(
    source: &FileSource,
    inspection: &XciInspection<'_>,
    output: &mut PeanutsPackageInspectionFfi,
    root_entries: *mut PeanutsPackageEntryFfi,
    root_capacity: usize,
    secure_entries: *mut PeanutsPackageEntryFfi,
    secure_capacity: usize,
) -> Result<(), i32> {
    output.format = PACKAGE_FORMAT_XCI;
    output.source_size = source.len();
    output.package_id = inspection.package_id;
    output.root_hfs0_offset = inspection.root_hfs0_offset;
    output.root_hfs0_header_size = inspection.root_header_size;
    output.root_header_hash_verified = u32::from(inspection.root_header_hash_verified);
    output.root_partition_count = u32::try_from(inspection.root_partitions.len())
        .map_err(|_| PACKAGE_FFI_XCI_PARSE_FAILED)?;
    output.root_partition_hashes_verified =
        u32::try_from(inspection.root_partition_hashes_verified)
            .map_err(|_| PACKAGE_FFI_XCI_PARSE_FAILED)?;
    output.root_partition_hash_bytes_verified = inspection.root_partition_hash_bytes_verified;
    output.secure_entry_count = u32::try_from(inspection.secure_entries.len())
        .map_err(|_| PACKAGE_FFI_XCI_PARSE_FAILED)?;
    output.secure_nca_count = u32::try_from(inspection.secure_nca_count())
        .map_err(|_| PACKAGE_FFI_XCI_PARSE_FAILED)?;
    output.secure_entry_hashes_verified =
        u32::try_from(inspection.secure_entry_hashes_verified)
            .map_err(|_| PACKAGE_FFI_XCI_PARSE_FAILED)?;
    output.secure_hash_bytes_verified = inspection.secure_hash_bytes_verified;

    let root_count = inspection.root_partitions.len().min(root_capacity);
    for (index, entry) in inspection.root_partitions.iter().take(root_count).enumerate() {
        // SAFETY: caller capacity has been checked against the output pointer.
        unsafe {
            write_entry(
                root_entries,
                index,
                &entry.name,
                entry.offset,
                entry.size,
                entry.hashed_size,
            )?;
        }
    }
    output.entries_written = u32::try_from(root_count)
        .map_err(|_| PACKAGE_FFI_INVALID_ARGUMENT)?;
    output.entries_truncated = u32::from(inspection.root_partitions.len() > root_count);

    let secure_count = inspection.secure_entries.len().min(secure_capacity);
    for (index, entry) in inspection.secure_entries.iter().take(secure_count).enumerate() {
        // SAFETY: caller capacity has been checked against the output pointer.
        unsafe {
            write_entry(
                secure_entries,
                index,
                &entry.name,
                entry.absolute_offset,
                entry.size,
                entry.hashed_size,
            )?;
        }
    }
    output.secure_entries_written = u32::try_from(secure_count)
        .map_err(|_| PACKAGE_FFI_INVALID_ARGUMENT)?;
    output.secure_entries_truncated =
        u32::from(inspection.secure_entries.len() > secure_count);
    Ok(())
}

/// Inspect an Android/Unix regular seekable file descriptor without taking
/// ownership of it. The Rust adapter duplicates the descriptor, uses
/// positional reads, and rejects sources that cannot support random access.
///
/// root_entries receives PFS0 entries or XCI root partitions. secure_entries
/// receives XCI secure-partition entries. Capacities are bounded to avoid
/// untrusted native callers requesting unbounded writes. Entries beyond the
/// supplied capacity are reported as truncated, not silently omitted.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_package_inspect_fd(
    file_descriptor: i32,
    output: *mut PeanutsPackageInspectionFfi,
    root_entries: *mut PeanutsPackageEntryFfi,
    root_capacity: usize,
    secure_entries: *mut PeanutsPackageEntryFfi,
    secure_capacity: usize,
) -> i32 {
    if output.is_null()
        || root_capacity > PACKAGE_FFI_MAX_ENTRIES
        || secure_capacity > PACKAGE_FFI_MAX_ENTRIES
        || (root_capacity != 0 && root_entries.is_null())
        || (secure_capacity != 0 && secure_entries.is_null())
    {
        return PACKAGE_FFI_INVALID_ARGUMENT;
    }

    // SAFETY: the ABI caller promises output points to one writable summary.
    let output = unsafe { &mut *output };
    *output = PeanutsPackageInspectionFfi::default();

    let source = match FileSource::from_borrowed_fd(file_descriptor) {
        Ok(source) => source,
        Err(_) => {
            output.error_code = PACKAGE_FFI_INVALID_DESCRIPTOR as u32;
            return PACKAGE_FFI_INVALID_DESCRIPTOR;
        }
    };
    output.source_size = source.len();

    let mut magic = [0u8; 4];
    if source.read_exact_at(0, &mut magic, source.len()).is_err() {
        output.error_code = PACKAGE_FFI_READ_FAILED as u32;
        return PACKAGE_FFI_READ_FAILED;
    }

    if &magic == b"PFS0" {
        let archive = match Pfs0Archive::parse(&source) {
            Ok(archive) => archive,
            Err(error) => {
                output.format = PACKAGE_FORMAT_PFS0;
                output.error_code = pfs0_error_code(&error);
                return PACKAGE_FFI_PFS0_PARSE_FAILED;
            }
        };
        return match fill_pfs0(&source, &archive, output, root_entries, root_capacity) {
            Ok(()) => PACKAGE_FFI_SUCCESS,
            Err(error) => {
                output.error_code = error as u32;
                error
            }
        };
    }

    if &magic == b"HEAD" || source.len() > super::xci::CARD_HEADER_OFFSET + 0x104 {
        // XCI CardHeader HEAD magic resides at offset 0x1100, not at byte zero.
        // Let XciReader validate the complete header before classifying errors.
        let inspection = match XciReader::parse(&source) {
            Ok(inspection) => inspection,
            Err(_) => {
                output.format = PACKAGE_FORMAT_XCI;
                output.error_code = PACKAGE_FFI_XCI_PARSE_FAILED as u32;
                return PACKAGE_FFI_XCI_PARSE_FAILED;
            }
        };
        return match fill_xci(
            &source,
            &inspection,
            output,
            root_entries,
            root_capacity,
            secure_entries,
            secure_capacity,
        ) {
            Ok(()) => PACKAGE_FFI_SUCCESS,
            Err(error) => {
                output.error_code = error as u32;
                error
            }
        };
    }

    output.error_code = PACKAGE_FFI_UNSUPPORTED_FORMAT as u32;
    PACKAGE_FFI_UNSUPPORTED_FORMAT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_layout_matches_the_native_header_contract() {
        assert!(abi_self_check());
    }
}
