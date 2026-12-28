//! Rust-only Android application shared-library entrypoint.
//!
//! The NativeActivity, UI, Vulkan runtime, package ingress and emulation core
//! are Rust-owned. This cdylib is the APK's native entrypoint and contains no
//! Kotlin/Java Activity or C++ application layer.

#[cfg(target_os = "android")]
pub use peanuts_graphics_core::android_native_activity::android_main;

/// ABI marker used by the pure-Rust APK acceptance check.
#[unsafe(no_mangle)]
pub extern "C" fn peanuts_android_app_abi_version() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    #[test]
    fn application_abi_version_is_stable() {
        assert_eq!(super::peanuts_android_app_abi_version(), 1);
    }
}
