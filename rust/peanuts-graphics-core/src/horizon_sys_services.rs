//! Horizon lightweight boot services: `set`, `set:sys`, `time:u`, `apm`, `acc:u0`.
//!
//! Every command ID, enum value, and struct layout is verified directly against
//! public ISC-licensed `switchbrew/libnx/nx/source/services/{set,time,apm,acc}.c`
//! and their corresponding headers.

use std::time::{SystemTime, UNIX_EPOCH};

// ---- `set` / `set:sys` (verified libnx `set.c` / `set.h`) ----
pub const SET_CMD_GET_LANGUAGE_CODE: u32 = 0;
pub const SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_OLD: u32 = 1;
pub const SET_CMD_MAKE_LANGUAGE_CODE: u32 = 2;
pub const SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_OLD: u32 = 3;
pub const SET_CMD_GET_REGION_CODE: u32 = 4;
pub const SET_CMD_GET_AVAILABLE_LANGUAGE_CODES_NEW: u32 = 5;
pub const SET_CMD_GET_AVAILABLE_LANGUAGE_CODE_COUNT_NEW: u32 = 6;
pub const SET_CMD_GET_QUEST_FLAG: u32 = 8;
pub const SET_CMD_GET_DEVICE_NICKNAME: u32 = 11;

pub const SETSYS_CMD_GET_FIRMWARE_VERSION: u32 = 3;
pub const SETSYS_CMD_GET_FIRMWARE_VERSION2: u32 = 4;
pub const SETSYS_CMD_GET_COLOR_SET_ID: u32 = 23;
pub const SETSYS_CMD_GET_PRODUCT_MODEL: u32 = 79;
pub const SETSYS_CMD_GET_PLATFORM_REGION: u32 = 183;

pub const SET_REGION_USA: u32 = 1;
pub const COLOR_SET_ID_DARK: u32 = 1;
pub const SETSYS_PRODUCT_MODEL_NX: u32 = 1;
pub const SETSYS_PLATFORM_REGION_GLOBAL: u32 = 1;
pub const SETSYS_FIRMWARE_VERSION_BYTES: usize = 0x100;
pub const SETSYS_DEVICE_NICKNAME_BYTES: usize = 0x80;

pub const SUPPORTED_LANGUAGE_CODES: [u64; 1] = [u64::from_le_bytes(*b"en-US\0\0\0")];

/// `SetSysFirmwareVersion` (0x100 bytes, verified `services/set.h`).
pub fn build_firmware_version(clear_revision: bool) -> [u8; SETSYS_FIRMWARE_VERSION_BYTES] {
    let mut out = [0u8; SETSYS_FIRMWARE_VERSION_BYTES];
    out[0] = 17; // major (matches Android 17 / modern Horizon target label)
    out[1] = 0; // minor
    out[2] = 0; // micro
    if !clear_revision {
        out[4] = 1; // revision_major
        out[5] = 0; // revision_minor
    }
    let platform = b"NX";
    out[0x08..0x08 + platform.len()].copy_from_slice(platform);
    let display_ver = b"17.0.0";
    out[0x68..0x68 + display_ver.len()].copy_from_slice(display_ver);
    let display_title = b"Peanuts Atmosphere 17.0.0";
    out[0x80..0x80 + display_title.len()].copy_from_slice(display_title);
    out
}

pub fn build_device_nickname() -> [u8; SETSYS_DEVICE_NICKNAME_BYTES] {
    let mut out = [0u8; SETSYS_DEVICE_NICKNAME_BYTES];
    let nick = b"Peanuts";
    out[..nick.len()].copy_from_slice(nick);
    out
}

// ---- `time:u` (verified libnx `time.c` / `time.h`) ----
pub const TIME_CMD_GET_USER_SYSTEM_CLOCK: u32 = 0;
pub const TIME_CMD_GET_NETWORK_SYSTEM_CLOCK: u32 = 1;
pub const TIME_CMD_GET_STEADY_CLOCK: u32 = 2;
pub const TIME_CMD_GET_TIME_ZONE_SERVICE: u32 = 3;
pub const TIME_CMD_GET_LOCAL_SYSTEM_CLOCK: u32 = 4;

pub const TIME_SYSCLK_CMD_GET_CURRENT_TIME: u32 = 0;
pub const TIME_STEADY_CMD_GET_TIME_POINT: u32 = 0;
pub const TIME_STEADY_CMD_GET_INTERNAL_OFFSET: u32 = 200;
pub const TIME_TZ_CMD_GET_DEVICE_LOCATION_NAME: u32 = 0;
pub const TIME_LOCATION_NAME_BYTES: usize = 0x24;

pub const STEADY_CLOCK_SOURCE_ID: [u8; 16] = *b"PEANUTS-STEADY01";

pub fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---- `apm` (verified libnx `apm.c` / `apm.h`) ----
pub const APM_CMD_OPEN_SESSION: u32 = 0;
pub const APM_CMD_GET_PERFORMANCE_MODE: u32 = 1;
pub const APM_SESSION_CMD_SET_PERF_CONFIG: u32 = 0;
pub const APM_SESSION_CMD_GET_PERF_CONFIG: u32 = 1;
pub const APM_PERF_MODE_NORMAL: u32 = 0;

// ---- `acc:u0` (verified libnx `acc.c` / `acc.h`) ----
pub const ACC_CMD_GET_USER_COUNT: u32 = 0;
pub const ACC_CMD_LIST_ALL_USERS: u32 = 2;
pub const ACC_CMD_GET_LAST_OPENED_USER: u32 = 4;
pub const ACC_CMD_GET_PROFILE: u32 = 5;
pub const ACC_CMD_IS_USER_REG_PERMITTED: u32 = 50;
pub const ACC_CMD_TRY_SELECT_USER_NO_UI: u32 = 51;
pub const ACC_CMD_INIT_APP_INFO_OLD: u32 = 100;
pub const ACC_CMD_INIT_APP_INFO_NEW: u32 = 140;

pub const ACC_PROFILE_CMD_GET: u32 = 0;
pub const ACC_PROFILE_CMD_GET_BASE: u32 = 1;
pub const ACC_PROFILE_BASE_BYTES: usize = 0x38; // uid[16] + lastEdit[8] + nickname[32]
pub const ACC_USER_DATA_BYTES: usize = 0x80;

pub const DEFAULT_LOCAL_USER_UID: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x53, 0x54, 0x55, 0x4E, 0x41, 0x45, 0x50,
];

pub fn build_default_profile_base() -> [u8; ACC_PROFILE_BASE_BYTES] {
    let mut out = [0u8; ACC_PROFILE_BASE_BYTES];
    out[..16].copy_from_slice(&DEFAULT_LOCAL_USER_UID);
    // lastEditTimestamp stays 0; nickname at +0x18..+0x38.
    let nick = b"Player";
    out[0x18..0x18 + nick.len()].copy_from_slice(nick);
    out
}

pub struct SysServicesState {
    pub apm_perf_config_normal: u32,
    pub apm_perf_config_boost: u32,
    pub acc_app_initialized: bool,
}

impl Default for SysServicesState {
    fn default() -> Self {
        Self::new()
    }
}

impl SysServicesState {
    pub const fn new() -> Self {
        Self {
            apm_perf_config_normal: 0x0002_0003,
            apm_perf_config_boost: 0x0001_0004,
            acc_app_initialized: false,
        }
    }
}

pub const fn abi_self_check() -> bool {
    SETSYS_FIRMWARE_VERSION_BYTES == 0x100
        && SETSYS_DEVICE_NICKNAME_BYTES == 0x80
        && ACC_PROFILE_BASE_BYTES == 0x38
        && ACC_USER_DATA_BYTES == 0x80
        && TIME_LOCATION_NAME_BYTES == 0x24
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_verified_firmware_and_profile_structs() {
        let fw1 = build_firmware_version(true);
        assert_eq!(fw1[0], 17);
        assert_eq!(fw1[4], 0);
        assert_eq!(&fw1[0x08..0x0A], b"NX");
        assert_eq!(&fw1[0x68..0x6E], b"17.0.0");

        let fw2 = build_firmware_version(false);
        assert_eq!(fw2[4], 1);

        let prof = build_default_profile_base();
        assert_eq!(&prof[..16], &DEFAULT_LOCAL_USER_UID);
        assert_eq!(&prof[0x18..0x1E], b"Player");
        assert!(current_unix_seconds() > 1_700_000_000);
    }
}
