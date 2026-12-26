//! Horizon `vi:u` (`IApplicationDisplayService` / `IHOSBinderDriver`) service state.
//!
//! Command IDs and enums are verified directly against public ISC-licensed
//! `switchbrew/libnx/nx/source/services/vi.c` and `vi.h`.
//! `IHOSBinderDriver` parcel transactions remain explicitly fail-closed until
//! the `nvnflinger` BufferQueue layer is implemented in Step 6b.

use crate::horizon_fsp::horizon_result;

pub const VI_MODULE: u32 = 114;
pub const RESULT_VI_NOT_FOUND: u64 = horizon_result(VI_MODULE, 7);

// Verified Switchbrew VI_services / libnx `vi.c` / `vi.h` command IDs.
pub const VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP: u32 = 0;
pub const VI_SYS_ROOT_CMD_GET_DISPLAY_SERVICE: u32 = 1;
pub const VI_MGR_ROOT_CMD_GET_DISPLAY_SERVICE: u32 = 2;

pub const VI_DISP_CMD_GET_RELAY_SERVICE: u32 = 100;
pub const VI_DISP_CMD_LIST_DISPLAYS: u32 = 1000;
pub const VI_DISP_CMD_OPEN_DISPLAY: u32 = 1010;
pub const VI_DISP_CMD_OPEN_DEFAULT_DISPLAY: u32 = 1011;
pub const VI_DISP_CMD_CLOSE_DISPLAY: u32 = 1020;
pub const VI_DISP_CMD_GET_DISPLAY_RESOLUTION: u32 = 1102;
pub const VI_DISP_CMD_OPEN_LAYER: u32 = 2020;
pub const VI_DISP_CMD_CLOSE_LAYER: u32 = 2021;
pub const VI_DISP_CMD_SET_LAYER_SCALING_MODE: u32 = 2101;
pub const VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT: u32 = 5202;

pub const VI_DISPLAY_INFO_BYTES: usize = 0x60;
pub const DEFAULT_DISPLAY_ID: u64 = 1;
pub const DEFAULT_LAYER_ID: u64 = 1;
pub const DEFAULT_HANDHELD_WIDTH: i64 = 1280;
pub const DEFAULT_HANDHELD_HEIGHT: i64 = 720;
pub const DEFAULT_DISPLAY_MAX_WIDTH: u64 = 1920;
pub const DEFAULT_DISPLAY_MAX_HEIGHT: u64 = 1080;

/// Build Switchbrew-verified `nn::vi::DisplayInfo` (`0x60` bytes) for `"Default"`.
pub fn build_default_display_info() -> [u8; VI_DISPLAY_INFO_BYTES] {
    let mut info = [0u8; VI_DISPLAY_INFO_BYTES];
    info[..7].copy_from_slice(b"Default");
    info[0x40] = 1; // HasLayerLimit
    info[0x48..0x50].copy_from_slice(&1u64.to_le_bytes()); // LayerCountMax
    info[0x50..0x58].copy_from_slice(&DEFAULT_DISPLAY_MAX_WIDTH.to_le_bytes());
    info[0x58..0x60].copy_from_slice(&DEFAULT_DISPLAY_MAX_HEIGHT.to_le_bytes());
    info
}

pub struct ViServiceState {
    pub display_open: bool,
    pub layer_open: bool,
    pub scaling_mode: u32,
    pub vsync_event: Option<(u32, u32)>,
    pub vsync_count: u64,
}

impl Default for ViServiceState {
    fn default() -> Self {
        Self::new()
    }
}

impl ViServiceState {
    pub fn new() -> Self {
        Self {
            display_open: false,
            layer_open: false,
            scaling_mode: 0,
            vsync_event: None,
            vsync_count: 0,
        }
    }

    pub fn open_display(&mut self, name_bytes: &[u8]) -> Result<u64, u64> {
        let end = name_bytes
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(name_bytes.len());
        if &name_bytes[..end] == b"Default" {
            self.display_open = true;
            Ok(DEFAULT_DISPLAY_ID)
        } else {
            Err(RESULT_VI_NOT_FOUND)
        }
    }

    pub fn close_display(&mut self, display_id: u64) -> Result<(), u64> {
        if display_id != DEFAULT_DISPLAY_ID || !self.display_open {
            return Err(RESULT_VI_NOT_FOUND);
        }
        self.display_open = false;
        self.layer_open = false;
        Ok(())
    }

    pub fn open_layer(&mut self, display_name: &[u8], layer_id: u64) -> Result<(), u64> {
        let end = display_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(display_name.len());
        if &display_name[..end] != b"Default" || !self.display_open || layer_id != DEFAULT_LAYER_ID {
            return Err(RESULT_VI_NOT_FOUND);
        }
        self.layer_open = true;
        Ok(())
    }

    pub fn close_layer(&mut self, layer_id: u64) -> Result<(), u64> {
        if layer_id != DEFAULT_LAYER_ID || !self.layer_open {
            return Err(RESULT_VI_NOT_FOUND);
        }
        self.layer_open = false;
        Ok(())
    }
}

pub const fn abi_self_check() -> bool {
    VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP == 0
        && VI_SYS_ROOT_CMD_GET_DISPLAY_SERVICE == 1
        && VI_MGR_ROOT_CMD_GET_DISPLAY_SERVICE == 2
        && VI_DISP_CMD_LIST_DISPLAYS == 1000
        && VI_DISP_CMD_OPEN_DISPLAY == 1010
        && VI_DISP_CMD_OPEN_DEFAULT_DISPLAY == 1011
        && VI_DISP_CMD_CLOSE_LAYER == 2021
        && VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT == 5202
        && VI_DISPLAY_INFO_BYTES == 0x60
}
