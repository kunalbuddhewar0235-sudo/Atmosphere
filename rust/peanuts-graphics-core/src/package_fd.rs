//! Rust-owned, descriptor-backed NSP/XCI inspection for Android SAF ingress.
//!
//! The caller transfers one duplicated file descriptor into this API. The
//! descriptor is wrapped in FileSource, which keeps bounded random-access reads
//! and detects ordinary source mutation without materializing the package.

use crate::package::{
    pfs0::Pfs0Archive,
    xci::XciReader,
    FileSource,
    ReadAt,
    SourceReadError,
};

use std::fs::File;
use std::os::fd::FromRawFd;

pub const PACKAGE_INSPECTION_ABI_VERSION: u32 = 1;
pub const PACKAGE_FORMAT_UNKNOWN: u32 = 0;
pub const PACKAGE_FORMAT_PFS0: u32 = 1;
pub const PACKAGE_FORMAT_XCI: u32 = 2;

pub const PACKAGE_INSPECTION_OK: i32 = 0;
pub const PACKAGE_INSPECTION_INVALID_FD: i32 = -1;
pub const PACKAGE_INSPECTION_NULL_OUTPUT: i32 = -2;
pub const PACKAGE_INSPECTION_SOURCE_OPEN_FAILED: i32 = -3;
pub const PACKAGE_INSPECTION_PFS0_INVALID: i32 = -4;
pub const PACKAGE_INSPECTION_XCI_INVALID: i32 = -5;
pub const PACKAGE_INSPECTION_UNSUPPORTED_FORMAT: i32 = -6;
pub const PACKAGE_INSPECTION_SOURCE_CHANGED: i32 = -7;
pub const PACKAGE_INSPECTION_READ_FAILED: i32 = -8;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsPackageInspectionReport {
    pub abi_version: u32,
    pub status: i32,
    pub format: u32,
    pub reserved: u32,
    pub source_size_bytes: u64,
    pub entry_count: u64,
    pub nca_count: u64,
    pub data_region_size_bytes: u64,
    pub root_partition_count: u64,
    pub secure_entry_count: u64,
    pub secure_nca_count: u64,
    pub root_hashes_verified: u64,
    pub secure_hashes_verified: u64,
    pub root_hash_bytes_verified: u64,
    pub secure_hash_bytes_verified: u64,
}

impl PeanutsPackageInspectionReport {
    fn new(status: i32) -> Self {
        Self {
            abi_version: PACKAGE_INSPECTION_ABI_VERSION,
            status,
            ..Self::default()
        }
    }
}

fn is_nca_name(name: &str) -> bool {
    // Match the existing package inspector's exact lowercase NCA suffix rule.
    name.ends_with(".nca")
}

fn inspect_source(
    source: &dyn ReadAt,
) -> Result<PeanutsPackageInspectionReport, i32> {
    if !source.is_stable() {
        return Err(PACKAGE_INSPECTION_SOURCE_CHANGED);
    }
    let source_size = source.len();
    let mut magic = [0u8; 4];
    source
        .read_exact_at(0, &mut magic, source_size)
        .map_err(|error| match error {
            SourceReadError::SourceChanged => PACKAGE_INSPECTION_SOURCE_CHANGED,
            SourceReadError::OutOfBounds | SourceReadError::ReadFailed => {
                PACKAGE_INSPECTION_READ_FAILED
            }
        })?;

    let mut report = if &magic == b"PFS0" {
        let archive = Pfs0Archive::parse(source)
            .map_err(|_| PACKAGE_INSPECTION_PFS0_INVALID)?;
        let entry_count = u64::try_from(archive.entries().len())
            .map_err(|_| PACKAGE_INSPECTION_PFS0_INVALID)?;
        let nca_count = u64::try_from(
            archive.entries().iter().filter(|entry| is_nca_name(&entry.name)).count(),
        )
        .map_err(|_| PACKAGE_INSPECTION_PFS0_INVALID)?;

        PeanutsPackageInspectionReport {
            abi_version: PACKAGE_INSPECTION_ABI_VERSION,
            status: PACKAGE_INSPECTION_OK,
            format: PACKAGE_FORMAT_PFS0,
            source_size_bytes: source_size,
            entry_count,
            nca_count,
            data_region_size_bytes: archive.data_region_size(),
            ..PeanutsPackageInspectionReport::default()
        }
    } else {
        // The XCI CardHeader starts at 0x1000 and contains HEAD at +0x100.
        const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
        let mut card_magic = [0u8; 4];
        source
            .read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_size)
            .map_err(|error| match error {
                SourceReadError::SourceChanged => PACKAGE_INSPECTION_SOURCE_CHANGED,
                SourceReadError::OutOfBounds => PACKAGE_INSPECTION_UNSUPPORTED_FORMAT,
                SourceReadError::ReadFailed => PACKAGE_INSPECTION_READ_FAILED,
            })?;
        if &card_magic != b"HEAD" {
            return Err(PACKAGE_INSPECTION_UNSUPPORTED_FORMAT);
        }

        let inspection =
            XciReader::parse(source).map_err(|_| PACKAGE_INSPECTION_XCI_INVALID)?;
        let secure_entry_count = u64::try_from(inspection.secure_entries.len())
            .map_err(|_| PACKAGE_INSPECTION_XCI_INVALID)?;
        let secure_nca_count = u64::try_from(inspection.secure_nca_count())
            .map_err(|_| PACKAGE_INSPECTION_XCI_INVALID)?;

        PeanutsPackageInspectionReport {
            abi_version: PACKAGE_INSPECTION_ABI_VERSION,
            status: PACKAGE_INSPECTION_OK,
            format: PACKAGE_FORMAT_XCI,
            source_size_bytes: source_size,
            entry_count: secure_entry_count,
            nca_count: secure_nca_count,
            root_partition_count: u64::try_from(inspection.root_partitions.len())
                .map_err(|_| PACKAGE_INSPECTION_XCI_INVALID)?,
            secure_entry_count,
            secure_nca_count,
            root_hashes_verified: inspection.root_partition_hashes_verified as u64,
            secure_hashes_verified: inspection.secure_entry_hashes_verified as u64,
            root_hash_bytes_verified: inspection.root_partition_hash_bytes_verified,
            secure_hash_bytes_verified: inspection.secure_hash_bytes_verified,
            ..PeanutsPackageInspectionReport::default()
        }
    };

    if !source.is_stable() || source.len() != source_size {
        return Err(PACKAGE_INSPECTION_SOURCE_CHANGED);
    }
    report.status = PACKAGE_INSPECTION_OK;
    Ok(report)
}

/// Inspect an owned file without crossing a C ABI boundary.
///
/// The file is consumed by this function and is closed on every return path.
/// Reads remain bounded and positional through FileSource; the package is
/// never materialized as a whole-file byte vector.
pub fn inspect_owned_file(file: File) -> Result<PeanutsPackageInspectionReport, i32> {
    inspect_owned_file_range(file, 0, None)
}

/// Inspect the logical range described by Android AssetFileDescriptor.
/// The backing file remains seekable and the package is never fully copied.
pub fn inspect_owned_file_range(
    file: File,
    start_offset: u64,
    range_length: Option<u64>,
) -> Result<PeanutsPackageInspectionReport, i32> {
    let source = FileSource::from_file(file)
        .map_err(|_| PACKAGE_INSPECTION_SOURCE_OPEN_FAILED)?;
    let backing_len = source.len();
    if start_offset > backing_len {
        return Err(PACKAGE_INSPECTION_READ_FAILED);
    }
    let available = backing_len - start_offset;
    let logical_len = range_length.unwrap_or(available);
    if logical_len > available {
        return Err(PACKAGE_INSPECTION_READ_FAILED);
    }
    let range = FileRangeSource {
        source: &source,
        start_offset,
        logical_len,
    };
    inspect_source(&range)
}

struct FileRangeSource<'a> {
    source: &'a FileSource,
    start_offset: u64,
    logical_len: u64,
}

impl ReadAt for FileRangeSource<'_> {
    fn len(&self) -> u64 {
        self.logical_len
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        let requested = u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.logical_len || requested > self.logical_len - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self.start_offset.checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        self.source.read_exact_at(absolute, output, self.source.len())
    }
}

/// Inspect a duplicated Android SAF file descriptor using Rust package readers.
///
/// # Safety
/// owned_fd must be an open descriptor that the caller transfers to this
/// function. It is closed on every return path. output must be null or point
/// to writable storage for one PeanutsPackageInspectionReport.
#[no_mangle]
pub unsafe extern "C" fn peanuts_package_inspect_owned_fd(
    owned_fd: i32,
    output: *mut PeanutsPackageInspectionReport,
) -> i32 {
    unsafe { peanuts_package_inspect_owned_fd_range(owned_fd, 0, u64::MAX, output) }
}

/// Range-aware Android SAF entry point. u64::MAX means the range extends to EOF.
#[no_mangle]
pub unsafe extern "C" fn peanuts_package_inspect_owned_fd_range(
    owned_fd: i32,
    start_offset: u64,
    range_length: u64,
    output: *mut PeanutsPackageInspectionReport,
) -> i32 {
    if owned_fd < 0 {
        if let Some(output) = unsafe { output.as_mut() } {
            *output = PeanutsPackageInspectionReport::new(PACKAGE_INSPECTION_INVALID_FD);
        }
        return PACKAGE_INSPECTION_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        drop(file);
        return PACKAGE_INSPECTION_NULL_OUTPUT;
    };
    *output_ref = PeanutsPackageInspectionReport::new(PACKAGE_INSPECTION_SOURCE_OPEN_FAILED);

    let requested_len = if range_length == u64::MAX { None } else { Some(range_length) };
    match inspect_owned_file_range(file, start_offset, requested_len) {
        Ok(report) => {
            *output_ref = report;
            PACKAGE_INSPECTION_OK
        }
        Err(status) => {
            *output_ref = PeanutsPackageInspectionReport::new(status);
            status
        }
    }
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
        && core::mem::size_of::<PeanutsPackageInspectionReport>() == 104
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::IntoRawFd;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

    fn temporary_package_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "peanuts-package-fd-{}-{}.nsp",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn one_entry_pfs0() -> Vec<u8> {
        // PFS0 uses a 0x10-byte header and 0x18-byte entry records.
        let mut bytes = vec![0u8; 50];
        bytes[0..4].copy_from_slice(b"PFS0");
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&6u32.to_le_bytes());
        // Header reserved word [12..16] remains zero.
        // One entry: u64 offset=0, u64 size=4, u32 name offset=0, u32 reserved=0.
        bytes[16..24].copy_from_slice(&0u64.to_le_bytes());
        bytes[24..32].copy_from_slice(&4u64.to_le_bytes());
        bytes[32..36].copy_from_slice(&0u32.to_le_bytes());
        bytes[36..40].copy_from_slice(&0u32.to_le_bytes());
        bytes[40..46].copy_from_slice(b"a.nca\0");
        bytes[46..50].copy_from_slice(b"NCA!");
        bytes
    }

    #[test]
    fn inspects_owned_file_through_safe_rust_api() {
        let path = temporary_package_path();
        let mut file = File::create(&path).unwrap();
        file.write_all(&one_entry_pfs0()).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let file = File::open(&path).unwrap();
        let report = inspect_owned_file(file).unwrap();
        assert_eq!(report.abi_version, PACKAGE_INSPECTION_ABI_VERSION);
        assert_eq!(report.status, PACKAGE_INSPECTION_OK);
        assert_eq!(report.format, PACKAGE_FORMAT_PFS0);
        assert_eq!(report.source_size_bytes, 50);
        assert_eq!(report.entry_count, 1);
        assert_eq!(report.nca_count, 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn inspects_owned_descriptor_with_rust_pfs0_parser() {
        let path = temporary_package_path();
        let mut file = File::create(&path).unwrap();
        file.write_all(&one_entry_pfs0()).unwrap();
        file.sync_all().unwrap();
        drop(file);

        let file = File::open(&path).unwrap();
        let owned_fd = file.into_raw_fd();
        let mut report = PeanutsPackageInspectionReport::default();
        let status = unsafe { peanuts_package_inspect_owned_fd(owned_fd, &mut report) };

        assert_eq!(status, PACKAGE_INSPECTION_OK);
        assert_eq!(report.abi_version, PACKAGE_INSPECTION_ABI_VERSION);
        assert_eq!(report.status, PACKAGE_INSPECTION_OK);
        assert_eq!(report.format, PACKAGE_FORMAT_PFS0);
        assert_eq!(report.source_size_bytes, 50);
        assert_eq!(report.entry_count, 1);
        assert_eq!(report.nca_count, 1);
        assert_eq!(report.data_region_size_bytes, 4);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn handles_null_output_without_panicking() {
        let path = temporary_package_path();
        std::fs::write(&path, one_entry_pfs0()).unwrap();
        let owned_fd = File::open(&path).unwrap().into_raw_fd();
        let status = unsafe {
            peanuts_package_inspect_owned_fd(owned_fd, core::ptr::null_mut())
        };
        assert_eq!(status, PACKAGE_INSPECTION_NULL_OUTPUT);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_invalid_descriptor_without_panicking() {
        let mut report = PeanutsPackageInspectionReport::default();
        let status = unsafe { peanuts_package_inspect_owned_fd(-1, &mut report) };
        assert_eq!(status, PACKAGE_INSPECTION_INVALID_FD);
        assert_eq!(report.status, PACKAGE_INSPECTION_INVALID_FD);
    }

    #[test]
    fn rejects_unrecognized_package_magic() {
        let path = temporary_package_path();
        std::fs::write(&path, b"not a package").unwrap();
        let owned_fd = File::open(&path).unwrap().into_raw_fd();
        let mut report = PeanutsPackageInspectionReport::default();
        let status = unsafe { peanuts_package_inspect_owned_fd(owned_fd, &mut report) };
        assert_eq!(status, PACKAGE_INSPECTION_UNSUPPORTED_FORMAT);
        assert_eq!(report.status, PACKAGE_INSPECTION_UNSUPPORTED_FORMAT);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn verifies_stable_report_layout() {
        assert!(abi_self_check());
    }
}
