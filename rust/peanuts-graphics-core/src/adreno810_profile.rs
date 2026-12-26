//! Nothing Phone 3a (A059) Adreno 810 production Vulkan profile.
//!
//! VROOOM is useful as a reference for Rust, AArch64/NEON, bounded memory,
//! and Vulkan implementation structure, but it is a CPU software ICD. The
//! production emulator must keep rendering on the Qualcomm GPU through a
//! compatible Turnip/Adreno Vulkan driver. This module validates that custom
//! driver selection is actually the expected A059 Adreno 810 + Turnip stack.

pub const A059_MODEL: &str = "A059";
pub const SNAPDRAGON_7S_GEN3: &str = "SM7635";
pub const ADRENO_810_NAME: &str = "Adreno (TM) 810";
pub const QUALCOMM_VULKAN_VENDOR_ID: u32 = 0x5143;
pub const VULKAN_1_3_API_VERSION: u32 = (1 << 22) | (3 << 12);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Adreno810ValidationError {
    NotQualcommVendor,
    NotAdreno810,
    VulkanApiBelow13,
    DriverIsNotTurnip,
}

/// Match the actual Vulkan physical-device identity, not Android model strings.
/// Qualcomm's Vulkan vendor ID is 0x5143; the device name must identify Adreno 810.
pub fn is_adreno_810_device(vendor_id: u32, device_name: &str) -> bool {
    if vendor_id != QUALCOMM_VULKAN_VENDOR_ID {
        return false;
    }
    let name = device_name.to_ascii_lowercase();
    name.contains("adreno") && name.contains("810")
}

/// Detect Mesa Turnip/Freedreno without depending on capitalization.
pub fn is_turnip_driver(driver_name: &str, driver_info: &str) -> bool {
    let name = driver_name.to_ascii_lowercase();
    let info = driver_info.to_ascii_lowercase();
    name.contains("turnip")
        || info.contains("turnip")
        || name.contains("freedreno")
        || info.contains("freedreno")
}

/// A custom loader is accepted by the A059 production shell only when Vulkan
/// reports the expected Qualcomm Adreno 810, Vulkan 1.3-or-newer, and Turnip.
/// A VROOOM/SwiftShader CPU ICD must not be mistaken for an Adreno hardware driver.
pub fn validate_custom_turnip(
    vendor_id: u32,
    device_name: &str,
    api_version: u32,
    driver_name: &str,
    driver_info: &str,
) -> Result<(), Adreno810ValidationError> {
    if vendor_id != QUALCOMM_VULKAN_VENDOR_ID {
        return Err(Adreno810ValidationError::NotQualcommVendor);
    }
    if !is_adreno_810_device(vendor_id, device_name) {
        return Err(Adreno810ValidationError::NotAdreno810);
    }
    if api_version < VULKAN_1_3_API_VERSION {
        return Err(Adreno810ValidationError::VulkanApiBelow13);
    }
    if !is_turnip_driver(driver_name, driver_info) {
        return Err(Adreno810ValidationError::DriverIsNotTurnip);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADRENO_810: &str = "Adreno (TM) 810";

    #[test]
    fn recognizes_nothing_phone_3a_adreno_810_identity() {
        assert!(is_adreno_810_device(QUALCOMM_VULKAN_VENDOR_ID, ADRENO_810));
        assert!(is_adreno_810_device(QUALCOMM_VULKAN_VENDOR_ID, "QUALCOMM Adreno 810"));
        assert!(!is_adreno_810_device(0x1234, ADRENO_810));
        assert!(!is_adreno_810_device(QUALCOMM_VULKAN_VENDOR_ID, "Adreno (TM) 830"));
        assert!(!is_adreno_810_device(QUALCOMM_VULKAN_VENDOR_ID, "VROOOM software device"));
    }

    #[test]
    fn recognizes_turnip_case_insensitively() {
        assert!(is_turnip_driver("Turnip", "Mesa 26.x"));
        assert!(is_turnip_driver("Mesa Vulkan", "turnip a810 build"));
        assert!(is_turnip_driver("freedreno", ""));
        assert!(!is_turnip_driver("Qualcomm", "Adreno Vulkan Driver"));
        assert!(!is_turnip_driver("VROOOM", "Software Vulkan 1.4"));
    }

    #[test]
    fn accepts_only_a_valid_adreno_810_turnip_stack() {
        assert_eq!(
            validate_custom_turnip(
                QUALCOMM_VULKAN_VENDOR_ID,
                ADRENO_810,
                VULKAN_1_3_API_VERSION,
                "Turnip",
                "Mesa A810"
            ),
            Ok(())
        );
        assert_eq!(
            validate_custom_turnip(
                QUALCOMM_VULKAN_VENDOR_ID,
                ADRENO_810,
                VULKAN_1_3_API_VERSION - 1,
                "Turnip",
                ""
            ),
            Err(Adreno810ValidationError::VulkanApiBelow13)
        );
        assert_eq!(
            validate_custom_turnip(
                QUALCOMM_VULKAN_VENDOR_ID,
                ADRENO_810,
                VULKAN_1_3_API_VERSION,
                "Qualcomm",
                "Adreno Vulkan"
            ),
            Err(Adreno810ValidationError::DriverIsNotTurnip)
        );
        assert_eq!(
            validate_custom_turnip(
                0x1234,
                ADRENO_810,
                VULKAN_1_3_API_VERSION,
                "Turnip",
                ""
            ),
            Err(Adreno810ValidationError::NotQualcommVendor)
        );
    }

    #[test]
    fn rejects_software_vulkan_devices_for_custom_turnip_activation() {
        assert_eq!(
            validate_custom_turnip(
                0,
                "VROOOM Software Vulkan 1.4",
                VULKAN_1_3_API_VERSION,
                "VROOOM",
                "CPU rasterizer"
            ),
            Err(Adreno810ValidationError::NotQualcommVendor)
        );
    }
}
