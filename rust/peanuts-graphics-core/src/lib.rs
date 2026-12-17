//! Minimal C ABI foundation for the Android native graphics library.
//!
//! The crate intentionally has no external dependencies yet. GPU memory and
//! Vulkan ownership stay in the existing C++ implementation until the FFI
//! boundary and Android build are verified on device.

const ABI_VERSION: u32 = 1;

/// Returns the version of the C ABI exported by this crate.
#[no_mangle]
pub extern "C" fn peanuts_rust_core_abi_version() -> u32 {
    ABI_VERSION
}

/// Performs a lightweight target/ABI sanity check during native library load.
///
/// The current Android application is arm64-v8a only. A 64-bit pointer width
/// is therefore a required property of this first integration step.
#[no_mangle]
pub extern "C" fn peanuts_rust_core_self_check() -> i32 {
    i32::from(core::mem::size_of::<usize>() == core::mem::size_of::<u64>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exports_expected_abi_version() {
        assert_eq!(peanuts_rust_core_abi_version(), 1);
    }

    #[test]
    fn reports_64_bit_pointer_width_for_arm64_builds() {
        assert_eq!(
            peanuts_rust_core_self_check(),
            i32::from(cfg!(target_pointer_width = "64"))
        );
    }
}
