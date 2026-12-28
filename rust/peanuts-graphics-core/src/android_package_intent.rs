//! Rust-owned package parser entrypoints for the no-JNI Android runtime.
//!
//! Android NativeActivity does not expose ContentResolver document descriptors
//! through its public NDK callback surface. Direct content:// URI ingress is
//! therefore intentionally unavailable here. Package files in the app-specific
//! Games/Updates/DLC folders are opened by android_saf and parsed in Rust.

use android_activity::AndroidApp;
use crate::package_fd::{
    inspect_owned_file, PeanutsPackageInspectionReport, PACKAGE_FORMAT_PFS0,
    PACKAGE_FORMAT_XCI, PACKAGE_INSPECTION_ABI_VERSION, PACKAGE_INSPECTION_OK,
};
use std::fs::File;

#[derive(Clone, Copy, Debug)]
pub struct LaunchPackageInspection {
    pub status: i32,
    pub report: PeanutsPackageInspectionReport,
}

/// The no-JNI NativeActivity path cannot inspect Android framework launch URIs.
pub fn inspect_launch_package(
    _app: &AndroidApp,
) -> Result<Option<LaunchPackageInspection>, String> {
    Ok(None)
}

/// Open a package from the app-specific role directory and inspect it with
/// the bounded parser. The descriptor is closed on every success/error path.
pub fn inspect_saf_package_document(
    app: &AndroidApp,
    role: crate::android_saf::SafTreeRole,
    document_id: &str,
) -> Result<LaunchPackageInspection, String> {
    let file: File = crate::android_saf::open_package_document(app, role, document_id)?;
    let (status, report) = match inspect_owned_file(file) {
        Ok(report) => (PACKAGE_INSPECTION_OK, report),
        Err(status) => {
            let report = PeanutsPackageInspectionReport {
                abi_version: PACKAGE_INSPECTION_ABI_VERSION,
                status,
                ..PeanutsPackageInspectionReport::default()
            };
            (status, report)
        }
    };
    Ok(LaunchPackageInspection { status, report })
}

pub fn log_launch_package_result(result: LaunchPackageInspection) {
    if result.status != PACKAGE_INSPECTION_OK {
        eprintln!(
            "Rust package ingress rejected content: status={} format={} size={}",
            result.status,
            result.report.format,
            result.report.source_size_bytes
        );
        return;
    }

    let format = match result.report.format {
        PACKAGE_FORMAT_PFS0 => "PFS0",
        PACKAGE_FORMAT_XCI => "XCI",
        _ => "unknown",
    };
    eprintln!(
        "Rust package parser inspected package structure: format={format} size={} entries={} nca_entries={} root_hashes={} secure_hashes={}",
        result.report.source_size_bytes,
        result.report.entry_count,
        result.report.nca_count,
        result.report.root_hashes_verified,
        result.report.secure_hashes_verified
    );
}
