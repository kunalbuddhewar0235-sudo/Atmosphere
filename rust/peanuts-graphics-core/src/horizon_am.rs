//! Horizon `appletOE` (`IApplicationProxy` and sub-interfaces) service state.
//!
//! Command IDs and enums are verified directly against public ISC-licensed
//! `switchbrew/libnx/nx/source/services/applet.c` and `applet.h`.
//! Defaults to Handheld operation mode (`0`) / Normal performance mode (`0`)
//! matching the Nothing Phone 3a (A059) handheld profile.

use crate::horizon_fsp::horizon_result;
use std::collections::VecDeque;

pub const AM_MODULE: u32 = 128;
pub const RESULT_AM_NO_MESSAGES: u64 = horizon_result(AM_MODULE, 3);

// Verified libnx `applet.c` command IDs.
pub const APPLET_OE_CMD_OPEN_APPLICATION_PROXY: u32 = 0;

pub const IAPP_PROXY_CMD_GET_COMMON_STATE_GETTER: u32 = 0;
pub const IAPP_PROXY_CMD_GET_SELF_CONTROLLER: u32 = 1;
pub const IAPP_PROXY_CMD_GET_WINDOW_CONTROLLER: u32 = 2;
pub const IAPP_PROXY_CMD_GET_AUDIO_CONTROLLER: u32 = 3;
pub const IAPP_PROXY_CMD_GET_DISPLAY_CONTROLLER: u32 = 4;
pub const IAPP_PROXY_CMD_GET_PROCESS_WINDING_CONTROLLER: u32 = 10;
pub const IAPP_PROXY_CMD_GET_LIBRARY_APPLET_CREATOR: u32 = 11;
pub const IAPP_PROXY_CMD_GET_APPLICATION_FUNCTIONS: u32 = 20;
pub const IAPP_PROXY_CMD_GET_DEBUG_FUNCTIONS: u32 = 1000;

pub const CSG_CMD_GET_EVENT_HANDLE: u32 = 0;
pub const CSG_CMD_RECEIVE_MESSAGE: u32 = 1;
pub const CSG_CMD_GET_OPERATION_MODE: u32 = 5;
pub const CSG_CMD_GET_PERFORMANCE_MODE: u32 = 6;
pub const CSG_CMD_GET_CURRENT_FOCUS_STATE: u32 = 9;

pub const SC_CMD_EXIT: u32 = 0;
pub const SC_CMD_LOCK_EXIT: u32 = 1;
pub const SC_CMD_UNLOCK_EXIT: u32 = 2;
pub const SC_CMD_SET_OPERATION_MODE_CHANGED_NOTIFICATION: u32 = 11;
pub const SC_CMD_SET_PERFORMANCE_MODE_CHANGED_NOTIFICATION: u32 = 12;
pub const SC_CMD_SET_FOCUS_HANDLING_MODE: u32 = 13;
pub const SC_CMD_SET_OUT_OF_FOCUS_SUSPENDING_ENABLED: u32 = 16;
pub const SC_CMD_CREATE_MANAGED_DISPLAY_LAYER: u32 = 40;

pub const WC_CMD_GET_APPLET_RESOURCE_USER_ID: u32 = 1;
pub const WC_CMD_ACQUIRE_FOREGROUND_RIGHTS: u32 = 10;

pub const AF_CMD_GET_DESIRED_LANGUAGE: u32 = 21;
pub const AF_CMD_NOTIFY_RUNNING: u32 = 40;
pub const AF_CMD_GET_PSEUDO_DEVICE_ID: u32 = 50;

pub const APPLET_OPERATION_MODE_HANDHELD: u8 = 0;
pub const APPLET_PERFORMANCE_MODE_NORMAL: u32 = 0;
pub const APPLET_FOCUS_STATE_IN_FOCUS: u8 = 1;
pub const APPLET_MESSAGE_FOCUS_STATE_CHANGED: u32 = 15;

pub struct AmServiceState {
    pub aruid: u64,
    pub managed_layer_id: u64,
    pub exit_lock_count: u32,
    pub exit_requested: bool,
    pub operation_mode_notify: bool,
    pub performance_mode_notify: bool,
    pub focus_handling_flags: [bool; 3],
    pub out_of_focus_suspending: bool,
    pub foreground_acquired: bool,
    pub notified_running: bool,
    pub desired_language: u64,
    pub pseudo_device_id: [u8; 16],
    pub message_event: Option<(u32, u32)>,
    messages: VecDeque<u32>,
}

impl Default for AmServiceState {
    fn default() -> Self {
        Self::new()
    }
}

impl AmServiceState {
    pub fn new() -> Self {
        let mut messages = VecDeque::new();
        messages.push_back(APPLET_MESSAGE_FOCUS_STATE_CHANGED);
        Self {
            aruid: 1,
            managed_layer_id: 1,
            exit_lock_count: 0,
            exit_requested: false,
            operation_mode_notify: false,
            performance_mode_notify: false,
            focus_handling_flags: [false; 3],
            out_of_focus_suspending: true,
            foreground_acquired: false,
            notified_running: false,
            desired_language: u64::from_le_bytes(*b"en-US\0\0\0"),
            pseudo_device_id: [
                0x50, 0x45, 0x41, 0x4E, 0x55, 0x54, 0x53, 0x01,
                0xA0, 0x59, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            ],
            message_event: None,
            messages,
        }
    }

    pub fn push_message(&mut self, msg: u32) {
        if self.messages.len() < 32 {
            self.messages.push_back(msg);
        }
    }

    pub fn pop_message(&mut self) -> Option<u32> {
        self.messages.pop_front()
    }

    pub fn has_messages(&self) -> bool {
        !self.messages.is_empty()
    }
}

pub const fn abi_self_check() -> bool {
    SC_CMD_LOCK_EXIT == 1
        && SC_CMD_UNLOCK_EXIT == 2
        && SC_CMD_CREATE_MANAGED_DISPLAY_LAYER == 40
        && AF_CMD_GET_DESIRED_LANGUAGE == 21
        && AF_CMD_NOTIFY_RUNNING == 40
}
