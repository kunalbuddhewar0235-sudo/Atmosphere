//! Horizon `vi:u` (`IApplicationDisplayService` / `IHOSBinderDriver`) service state.
//!
//! Command IDs and enums are verified directly against public ISC-licensed
//! `switchbrew/libnx/nx/source/services/vi.c` and `vi.h`.
//! `IHOSBinderDriver` parcel transactions remain explicitly fail-closed until
//! the `nvnflinger` BufferQueue layer is implemented in Step 6b.

use crate::horizon_fsp::horizon_result;

pub const VI_MODULE: u32 = 114;
pub const RESULT_VI_NOT_FOUND: u64 = horizon_result(VI_MODULE, 7);

// Verified libnx `vi.c` / `vi.h` command IDs.
pub const VI_ROOT_CMD_GET_DISPLAY_SERVICE_APP: u32 = 0;

pub const VI_DISP_CMD_GET_RELAY_SERVICE: u32 = 100;
pub const VI_DISP_CMD_OPEN_DISPLAY: u32 = 1010;
pub const VI_DISP_CMD_CLOSE_DISPLAY: u32 = 1020;
pub const VI_DISP_CMD_GET_DISPLAY_RESOLUTION: u32 = 1102;
pub const VI_DISP_CMD_OPEN_LAYER: u32 = 2020;
pub const VI_DISP_CMD_CLOSE_LAYER: u32 = 2021;
pub const VI_DISP_CMD_SET_LAYER_SCALING_MODE: u32 = 2101;
pub const VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT: u32 = 5202;

pub const DEFAULT_DISPLAY_ID: u64 = 1;
pub const DEFAULT_LAYER_ID: u64 = 1;
pub const DEFAULT_HANDHELD_WIDTH: i64 = 1280;
pub const DEFAULT_HANDHELD_HEIGHT: i64 = 720;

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
    VI_DISP_CMD_OPEN_DISPLAY == 1010
        && VI_DISP_CMD_CLOSE_LAYER == 2021
        && VI_DISP_CMD_GET_DISPLAY_VSYNC_EVENT == 5202
}
