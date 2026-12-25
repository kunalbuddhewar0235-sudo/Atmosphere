//! Lock-free system status, library snapshot, and UI action queue shared
//! between the Android event-driven bridge and the pure-Rust 120Hz UI loop.
//!
//! Android pushes updates only when state changes (BroadcastReceiver /
//! ConnectivityManager / BluetoothAdapter / BatteryManager). The render loop
//! performs only relaxed atomic loads and never polls JNI.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WifiConnectionState {
    Off = 0,
    Connecting = 1,
    Connected = 2,
}

impl WifiConnectionState {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connecting,
            2 => Self::Connected,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum BluetoothState {
    Off = 0,
    OnIdle = 1,
    Connected = 2,
}

impl BluetoothState {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::OnIdle,
            2 => Self::Connected,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemStatusSnapshot {
    pub wifi_state: WifiConnectionState,
    /// Signal strength bars in `0..=3`.
    pub wifi_bars: u8,
    pub bluetooth_state: BluetoothState,
    /// Battery percentage in `0..=100`.
    pub battery_pct: u8,
    pub battery_charging: bool,
    /// Local system clock minutes since midnight (`0..=1439`).
    pub clock_minutes: u16,
    pub prod_keys_loaded: bool,
    pub title_keys_loaded: bool,
    pub driver_is_turnip: bool,
    pub gamepad_connected: bool,
}

impl Default for SystemStatusSnapshot {
    fn default() -> Self {
        Self {
            wifi_state: WifiConnectionState::Off,
            wifi_bars: 0,
            bluetooth_state: BluetoothState::Off,
            battery_pct: 100,
            battery_charging: false,
            clock_minutes: 12 * 60,
            prod_keys_loaded: false,
            title_keys_loaded: false,
            driver_is_turnip: false,
            gamepad_connected: false,
        }
    }
}

/// Atomic backing store for `SystemStatusSnapshot`. Zero locks, zero heap use.
pub struct AtomicSystemStatus {
    wifi_state: AtomicU8,
    wifi_bars: AtomicU8,
    bt_state: AtomicU8,
    battery_pct: AtomicU8,
    battery_charging: AtomicBool,
    clock_minutes: AtomicU32,
    flags: AtomicU32,
    revision: AtomicU64,
}

const FLAG_PROD_KEYS: u32 = 1 << 0;
const FLAG_TITLE_KEYS: u32 = 1 << 1;
const FLAG_TURNIP_DRIVER: u32 = 1 << 2;
const FLAG_GAMEPAD_CONNECTED: u32 = 1 << 3;

impl AtomicSystemStatus {
    pub const fn new() -> Self {
        Self {
            wifi_state: AtomicU8::new(0),
            wifi_bars: AtomicU8::new(0),
            bt_state: AtomicU8::new(0),
            battery_pct: AtomicU8::new(100),
            battery_charging: AtomicBool::new(false),
            clock_minutes: AtomicU32::new(12 * 60),
            flags: AtomicU32::new(0),
            revision: AtomicU64::new(0),
        }
    }

    pub fn update(&self, snap: SystemStatusSnapshot) {
        self.wifi_state.store(snap.wifi_state as u8, Ordering::Release);
        self.wifi_bars.store(snap.wifi_bars.min(3), Ordering::Release);
        self.bt_state.store(snap.bluetooth_state as u8, Ordering::Release);
        self.battery_pct.store(snap.battery_pct.min(100), Ordering::Release);
        self.battery_charging.store(snap.battery_charging, Ordering::Release);
        self.clock_minutes
            .store(u32::from(snap.clock_minutes % 1440), Ordering::Release);
        let mut flags = 0u32;
        if snap.prod_keys_loaded {
            flags |= FLAG_PROD_KEYS;
        }
        if snap.title_keys_loaded {
            flags |= FLAG_TITLE_KEYS;
        }
        if snap.driver_is_turnip {
            flags |= FLAG_TURNIP_DRIVER;
        }
        if snap.gamepad_connected {
            flags |= FLAG_GAMEPAD_CONNECTED;
        }
        self.flags.store(flags, Ordering::Release);
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub fn load(&self) -> SystemStatusSnapshot {
        let flags = self.flags.load(Ordering::Acquire);
        SystemStatusSnapshot {
            wifi_state: WifiConnectionState::from_u8(self.wifi_state.load(Ordering::Acquire)),
            wifi_bars: self.wifi_bars.load(Ordering::Acquire).min(3),
            bluetooth_state: BluetoothState::from_u8(self.bt_state.load(Ordering::Acquire)),
            battery_pct: self.battery_pct.load(Ordering::Acquire).min(100),
            battery_charging: self.battery_charging.load(Ordering::Acquire),
            clock_minutes: (self.clock_minutes.load(Ordering::Acquire) % 1440) as u16,
            prod_keys_loaded: (flags & FLAG_PROD_KEYS) != 0,
            title_keys_loaded: (flags & FLAG_TITLE_KEYS) != 0,
            driver_is_turnip: (flags & FLAG_TURNIP_DRIVER) != 0,
            gamepad_connected: (flags & FLAG_GAMEPAD_CONNECTED) != 0,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

impl Default for AtomicSystemStatus {
    fn default() -> Self {
        Self::new()
    }
}

/// One game tile entry supplied from Android SAF folder scans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiGameEntry {
    pub title: String,
    pub format: String,
    pub version: String,
    pub badge: String,
    pub accent_rgba: [u8; 4],
}

/// Pending actions requested by the pure-Rust Vulkan UI for the Android bridge
/// (SAF pickers, haptics, log sharing, settings dialogs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum UiActionCode {
    None = 0,
    LaunchGame = 1,
    OpenRomFolder = 2,
    OpenKeys = 3,
    OpenGraphics = 4,
    OpenControls = 5,
    OpenDiagnostics = 6,
    OpenSettings = 7,
    ExportLogs = 8,
    ToggleMute = 9,
    ToggleFpsHud = 10,
    ToggleTouchControls = 11,
    ToggleAspectFit = 12,
    ExitToHome = 13,
    HapticTick = 14,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiAction {
    pub code: UiActionCode,
    pub arg: u32,
}

impl UiAction {
    pub const NONE: Self = Self {
        code: UiActionCode::None,
        arg: 0,
    };

    pub const fn pack(self) -> u64 {
        ((self.code as u64) << 32) | (self.arg as u64)
    }

    pub const fn unpack(packed: u64) -> Self {
        let code = match (packed >> 32) as u32 {
            1 => UiActionCode::LaunchGame,
            2 => UiActionCode::OpenRomFolder,
            3 => UiActionCode::OpenKeys,
            4 => UiActionCode::OpenGraphics,
            5 => UiActionCode::OpenControls,
            6 => UiActionCode::OpenDiagnostics,
            7 => UiActionCode::OpenSettings,
            8 => UiActionCode::ExportLogs,
            9 => UiActionCode::ToggleMute,
            10 => UiActionCode::ToggleFpsHud,
            11 => UiActionCode::ToggleTouchControls,
            12 => UiActionCode::ToggleAspectFit,
            13 => UiActionCode::ExitToHome,
            14 => UiActionCode::HapticTick,
            _ => UiActionCode::None,
        };
        Self {
            code,
            arg: packed as u32,
        }
    }
}

static GLOBAL_SYSTEM_STATUS: AtomicSystemStatus = AtomicSystemStatus::new();
static GLOBAL_LIBRARY_VERSION: AtomicU64 = AtomicU64::new(0);
static GLOBAL_LIBRARY: OnceLock<Mutex<Vec<UiGameEntry>>> = OnceLock::new();
static GLOBAL_PENDING_ACTION: AtomicU64 = AtomicU64::new(0);

pub fn global_system_status() -> &'static AtomicSystemStatus {
    &GLOBAL_SYSTEM_STATUS
}

pub fn set_global_library(entries: Vec<UiGameEntry>) {
    let lock = GLOBAL_LIBRARY.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut slot) = lock.lock() {
        *slot = entries;
        GLOBAL_LIBRARY_VERSION.fetch_add(1, Ordering::Release);
    }
}

pub fn global_library_version() -> u64 {
    GLOBAL_LIBRARY_VERSION.load(Ordering::Acquire)
}

pub fn copy_global_library() -> Vec<UiGameEntry> {
    let lock = GLOBAL_LIBRARY.get_or_init(|| Mutex::new(Vec::new()));
    lock.lock().map(|g| g.clone()).unwrap_or_default()
}

pub fn push_global_ui_action(action: UiAction) {
    if action.code != UiActionCode::None {
        GLOBAL_PENDING_ACTION.store(action.pack(), Ordering::Release);
    }
}

pub fn take_global_ui_action() -> UiAction {
    UiAction::unpack(GLOBAL_PENDING_ACTION.swap(0, Ordering::AcqRel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_system_status_round_trips_without_loss() {
        let status = AtomicSystemStatus::new();
        assert_eq!(status.revision(), 0);
        let snap = SystemStatusSnapshot {
            wifi_state: WifiConnectionState::Connected,
            wifi_bars: 3,
            bluetooth_state: BluetoothState::Connected,
            battery_pct: 64,
            battery_charging: true,
            clock_minutes: 21 * 60 + 47,
            prod_keys_loaded: true,
            title_keys_loaded: true,
            driver_is_turnip: false,
            gamepad_connected: true,
        };
        status.update(snap);
        assert_eq!(status.revision(), 1);
        assert_eq!(status.load(), snap);
    }

    #[test]
    fn ui_action_pack_unpack_round_trips() {
        let action = UiAction {
            code: UiActionCode::LaunchGame,
            arg: 7,
        };
        assert_eq!(UiAction::unpack(action.pack()), action);
        assert_eq!(UiAction::unpack(0), UiAction::NONE);
    }
}
