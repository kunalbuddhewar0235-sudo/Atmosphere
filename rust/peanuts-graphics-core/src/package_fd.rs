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
use crate::metadata_nca_discovery::discover_verified_cnmt_from_pfs0;
use crate::nca_prod_keys::MAXIMUM_PROD_KEYS_BYTES;
use crate::nca_title_keys::MAXIMUM_TITLE_KEYS_BYTES;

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
    source: &FileSource,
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
    if owned_fd < 0 {
        if let Some(output) = unsafe { output.as_mut() } {
            *output = PeanutsPackageInspectionReport::new(PACKAGE_INSPECTION_INVALID_FD);
        }
        return PACKAGE_INSPECTION_INVALID_FD;
    }

    // Take ownership immediately so even a null output pointer closes the FD.
    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output_ref) = (unsafe { output.as_mut() }) else {
        drop(file);
        return PACKAGE_INSPECTION_NULL_OUTPUT;
    };
    *output_ref = PeanutsPackageInspectionReport::new(PACKAGE_INSPECTION_SOURCE_OPEN_FAILED);

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => return PACKAGE_INSPECTION_SOURCE_OPEN_FAILED,
    };

    match inspect_source(&source) {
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

pub const VERIFIED_CNMT_DISCOVERY_ABI_VERSION: u32 = 1;
pub const VERIFIED_CNMT_DISCOVERY_OK: i32 = 0;
pub const VERIFIED_CNMT_DISCOVERY_INVALID_FD: i32 = -20;
pub const VERIFIED_CNMT_DISCOVERY_INVALID_ARGUMENT: i32 = -21;
pub const VERIFIED_CNMT_DISCOVERY_SOURCE_OPEN_FAILED: i32 = -22;
pub const VERIFIED_CNMT_DISCOVERY_PACKAGE_INVALID: i32 = -23;
pub const VERIFIED_CNMT_DISCOVERY_FAILED: i32 = -24;
pub const VERIFIED_CNMT_DISCOVERY_OUTPUT_CAPACITY: i32 = -25;
pub const VERIFIED_CNMT_DISCOVERY_NAME_TOO_LONG: i32 = -26;
pub const VERIFIED_CNMT_DISCOVERY_MAXIMUM_OUTPUTS: usize = 32;
pub const VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY: usize = 128;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeanutsVerifiedCnmtSummary {
    pub title_id: u64,
    pub version: u32,
    pub content_record_count: u32,
    pub content_meta_record_count: u32,
    pub reserved: u32,
    pub metadata_nca_entry_name: [u8; VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY],
    pub cnmt_entry_name: [u8; VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY],
}

impl Default for PeanutsVerifiedCnmtSummary {
    fn default() -> Self {
        Self {
            title_id: 0,
            version: 0,
            content_record_count: 0,
            content_meta_record_count: 0,
            reserved: 0,
            metadata_nca_entry_name: [0; VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY],
            cnmt_entry_name: [0; VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsVerifiedCnmtDiscoveryReport {
    pub abi_version: u32,
    pub status: i32,
    pub nca_candidates_examined: u64,
    pub authenticated_metadata_nca_count: u64,
    pub rejected_metadata_nca_count: u64,
    pub discovered_cnmt_count: u64,
}

fn copy_discovery_name(
    source: &str,
    destination: &mut [u8; VERIFIED_CNMT_DISCOVERY_NAME_CAPACITY],
) -> Result<(), i32> {
    if source.len() >= destination.len() {
        return Err(VERIFIED_CNMT_DISCOVERY_NAME_TOO_LONG);
    }
    destination[..source.len()].copy_from_slice(source.as_bytes());
    Ok(())
}

/// Discover metadata NCAs and verify their contained CNMT records using Rust.
///
/// # Safety
/// The caller transfers ownership of owned_fd; it is closed on every return
/// path. Key pointers must reference readable buffers of the supplied lengths.
/// output must reference output_capacity writable summary records, and report
/// must reference one writable report structure.
#[no_mangle]
pub unsafe extern "C" fn peanuts_package_discover_verified_cnmt_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_size: usize,
    title_keys: *const u8,
    title_keys_size: usize,
    output: *mut PeanutsVerifiedCnmtSummary,
    output_capacity: usize,
    report: *mut PeanutsVerifiedCnmtDiscoveryReport,
) -> i32 {
    if owned_fd < 0 {
        if let Some(report) = unsafe { report.as_mut() } {
            *report = PeanutsVerifiedCnmtDiscoveryReport {
                abi_version: VERIFIED_CNMT_DISCOVERY_ABI_VERSION,
                status: VERIFIED_CNMT_DISCOVERY_INVALID_FD,
                ..PeanutsVerifiedCnmtDiscoveryReport::default()
            };
        }
        return VERIFIED_CNMT_DISCOVERY_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(report_out) = (unsafe { report.as_mut() }) else {
        drop(file);
        return VERIFIED_CNMT_DISCOVERY_INVALID_ARGUMENT;
    };
    *report_out = PeanutsVerifiedCnmtDiscoveryReport {
        abi_version: VERIFIED_CNMT_DISCOVERY_ABI_VERSION,
        status: VERIFIED_CNMT_DISCOVERY_INVALID_ARGUMENT,
        ..PeanutsVerifiedCnmtDiscoveryReport::default()
    };

    if prod_keys.is_null()
        || prod_keys_size == 0
        || prod_keys_size > MAXIMUM_PROD_KEYS_BYTES
        || title_keys_size > MAXIMUM_TITLE_KEYS_BYTES
        || (title_keys_size != 0 && title_keys.is_null())
        || output_capacity > VERIFIED_CNMT_DISCOVERY_MAXIMUM_OUTPUTS
        || (output_capacity != 0 && output.is_null())
    {
        report_out.status = VERIFIED_CNMT_DISCOVERY_INVALID_ARGUMENT;
        return VERIFIED_CNMT_DISCOVERY_INVALID_ARGUMENT;
    }

    let prod_key_bytes = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_size) };
    let title_key_bytes = if title_keys_size == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_size) })
    };

    let source = match FileSource::from_file(file) {
        Ok(source) => source,
        Err(_) => {
            report_out.status = VERIFIED_CNMT_DISCOVERY_SOURCE_OPEN_FAILED;
            return VERIFIED_CNMT_DISCOVERY_SOURCE_OPEN_FAILED;
        }
    };

    let archive = match Pfs0Archive::parse(&source) {
        Ok(archive) => archive,
        Err(_) => {
            report_out.status = VERIFIED_CNMT_DISCOVERY_PACKAGE_INVALID;
            return VERIFIED_CNMT_DISCOVERY_PACKAGE_INVALID;
        }
    };

    let discovery = match discover_verified_cnmt_from_pfs0(
        &archive,
        prod_key_bytes,
        title_key_bytes,
        0,
    ) {
        Ok(discovery) => discovery,
        Err(_) => {
            report_out.status = VERIFIED_CNMT_DISCOVERY_FAILED;
            return VERIFIED_CNMT_DISCOVERY_FAILED;
        }
    };

    report_out.nca_candidates_examined = discovery.nca_candidates_examined as u64;
    report_out.authenticated_metadata_nca_count =
        discovery.authenticated_metadata_nca_count as u64;
    report_out.rejected_metadata_nca_count = discovery.rejected_metadata_nca_count as u64;
    report_out.discovered_cnmt_count = discovery.discoveries.len() as u64;

    if discovery.discoveries.len() > output_capacity {
        report_out.status = VERIFIED_CNMT_DISCOVERY_OUTPUT_CAPACITY;
        return VERIFIED_CNMT_DISCOVERY_OUTPUT_CAPACITY;
    }

    if !discovery.discoveries.is_empty() {
        let output_slice = unsafe {
            core::slice::from_raw_parts_mut(output, discovery.discoveries.len())
        };
        for (index, discovered) in discovery.discoveries.iter().enumerate() {
            let summary = &mut output_slice[index];
            *summary = PeanutsVerifiedCnmtSummary::default();
            summary.title_id = discovered.cnmt.summary().title_id;
            summary.version = discovered.cnmt.summary().version;
            summary.content_record_count =
                match u32::try_from(discovered.cnmt.content_records().len()) {
                    Ok(value) => value,
                    Err(_) => {
                        report_out.status = VERIFIED_CNMT_DISCOVERY_FAILED;
                        return VERIFIED_CNMT_DISCOVERY_FAILED;
                    }
                };
            summary.content_meta_record_count =
                match u32::try_from(discovered.cnmt.content_meta_records().len()) {
                    Ok(value) => value,
                    Err(_) => {
                        report_out.status = VERIFIED_CNMT_DISCOVERY_FAILED;
                        return VERIFIED_CNMT_DISCOVERY_FAILED;
                    }
                };
            if let Err(status) = copy_discovery_name(
                &discovered.metadata_nca_entry_name,
                &mut summary.metadata_nca_entry_name,
            )
            .and_then(|_| {
                copy_discovery_name(&discovered.cnmt_entry_name, &mut summary.cnmt_entry_name)
            }) {
                report_out.status = status;
                return status;
            }
        }
    }

    report_out.status = VERIFIED_CNMT_DISCOVERY_OK;
    VERIFIED_CNMT_DISCOVERY_OK
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
        && core::mem::size_of::<PeanutsPackageInspectionReport>() == 104
        && core::mem::size_of::<PeanutsVerifiedCnmtSummary>() == 280
        && core::mem::size_of::<PeanutsVerifiedCnmtDiscoveryReport>() == 40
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
