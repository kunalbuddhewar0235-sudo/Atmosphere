//! Rust-owned validation for Android-selected diagnostic inputs.
//!
//! Android's Storage Access Framework owns document selection and descriptor
//! access. The accepted container signatures and input-kind decisions live
//! here so a mismatched document is rejected before package or key processing.

pub const PACKAGE_FORMAT_NSP: i32 = 0;
pub const PACKAGE_FORMAT_XCI: i32 = 1;
pub const PACKAGE_FORMAT_INVALID_ARGUMENT: i32 = -1;
pub const PACKAGE_FORMAT_TOO_SMALL: i32 = -2;
pub const PACKAGE_FORMAT_UNSUPPORTED: i32 = -3;
pub const PACKAGE_FORMAT_TRUNCATED_PFS0: i32 = -4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageFormat { Nsp, Xci }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageFormatError { TooSmall, Unsupported, TruncatedPfs0 }

/// Classify only PFS0 at file offset zero (NSP) or CardHeader HEAD at 0x1100 (XCI).
/// This input-kind gate is not a substitute for parsing the archive.
pub fn detect_package_format(
    file_size: u64,
    package_prefix: &[u8],
    xci_card_header_magic: &[u8],
) -> Result<PackageFormat, PackageFormatError> {
    if file_size < 4 {
        return Err(PackageFormatError::TooSmall);
    }

    // NSP has its identifying magic at byte zero. Do not require this read
    // for XCI: the XCI CardHeader signature is independently located at 0x1100.
    if package_prefix.len() >= 4 && &package_prefix[..4] == b"PFS0" {
        return if file_size >= 0x10 {
            Ok(PackageFormat::Nsp)
        } else {
            Err(PackageFormatError::TruncatedPfs0)
        };
    }

    if file_size >= 0x1104
        && xci_card_header_magic.len() >= 4
        && &xci_card_header_magic[..4] == b"HEAD"
    {
        return Ok(PackageFormat::Xci);
    }

    Err(PackageFormatError::Unsupported)
}

/// Stable FFI wrapper. Prefix buffers are read from the open Android file
/// descriptor by the thin JNI adapter; no whole package is copied into Rust.
#[no_mangle]
pub unsafe extern "C" fn peanuts_diagnostic_detect_package_format(
    file_size: u64,
    package_prefix: *const u8,
    package_prefix_size: usize,
    xci_card_header_magic: *const u8,
    xci_magic_size: usize,
) -> i32 {
    if file_size < 4 {
        return PACKAGE_FORMAT_TOO_SMALL;
    }
    if (package_prefix_size > 0 && package_prefix.is_null())
        || (xci_magic_size > 0 && xci_card_header_magic.is_null())
    {
        return PACKAGE_FORMAT_INVALID_ARGUMENT;
    }
    let package = if package_prefix_size == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(package_prefix, package_prefix_size) }
    };
    let xci = if xci_magic_size == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(xci_card_header_magic, xci_magic_size) }
    };
    match detect_package_format(file_size, package, xci) {
        Ok(PackageFormat::Nsp) => PACKAGE_FORMAT_NSP,
        Ok(PackageFormat::Xci) => PACKAGE_FORMAT_XCI,
        Err(PackageFormatError::TooSmall) => PACKAGE_FORMAT_TOO_SMALL,
        Err(PackageFormatError::Unsupported) => PACKAGE_FORMAT_UNSUPPORTED,
        Err(PackageFormatError::TruncatedPfs0) => PACKAGE_FORMAT_TRUNCATED_PFS0,
    }
}

pub fn abi_self_check() -> bool {
    PACKAGE_FORMAT_NSP == 0 && PACKAGE_FORMAT_XCI == 1
        && PACKAGE_FORMAT_INVALID_ARGUMENT == -1 && PACKAGE_FORMAT_TOO_SMALL == -2
        && PACKAGE_FORMAT_UNSUPPORTED == -3 && PACKAGE_FORMAT_TRUNCATED_PFS0 == -4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_nsp_only_from_pfs0_at_offset_zero() {
        assert_eq!(detect_package_format(0x1000,b"PFS0",b"xxxx"),Ok(PackageFormat::Nsp));
        assert_eq!(detect_package_format(0x0f,b"PFS0",b"HEAD"),Err(PackageFormatError::TruncatedPfs0));
    }
    #[test]
    fn recognizes_xci_only_from_head_at_card_header_offset() {
        assert_eq!(detect_package_format(0x1104,b"XCI!",b"HEAD"),Ok(PackageFormat::Xci));
        assert_eq!(detect_package_format(0x1104,b"XCI!",b"NOPE"),Err(PackageFormatError::Unsupported));
        assert_eq!(detect_package_format(0x1103,b"XCI!",b"HEAD"),Err(PackageFormatError::Unsupported));
    }
    #[test]
    fn recognizes_xci_when_offset_zero_prefix_cannot_be_read() {
        assert_eq!(
            detect_package_format(0x1104, b"", b"HEAD"),
            Ok(PackageFormat::Xci)
        );
    }

    #[test]
    fn ffi_recognizes_xci_without_offset_zero_prefix() {
        let card_magic = *b"HEAD";
        let status = unsafe {
            peanuts_diagnostic_detect_package_format(
                0x1104,
                core::ptr::null(),
                0,
                card_magic.as_ptr(),
                card_magic.len(),
            )
        };
        assert_eq!(status, PACKAGE_FORMAT_XCI);
    }

    #[test]
    fn rejects_wrong_magic_short_files_and_partial_prefixes() {
        assert_eq!(detect_package_format(3,b"???",b""),Err(PackageFormatError::TooSmall));
        assert_eq!(detect_package_format(0x2000,b"NSP!",b"NOPE"),Err(PackageFormatError::Unsupported));
        assert_eq!(detect_package_format(0x2000,b"PF",b"NOPE"),Err(PackageFormatError::Unsupported));
    }
    #[test]
    fn abi_status_values_are_stable() { assert!(abi_self_check()); }
}
