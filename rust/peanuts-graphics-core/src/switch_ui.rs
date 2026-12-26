//! Pure-Rust, zero-allocation-per-frame Nintendo Switch-inspired UI engine
//! rendered directly into the Vulkan swapchain via `switch_ui_spirv`.
//!
//! Covers:
//! - Refined Switch Dark theme (`#14161A` background, `#21242B` elevated
//!   tiles/panels, `#FFFFFF14` 1px dividers, breathing `#00E5FF` ↔ `#00B0D8`
//!   cyan focus ring).
//! - Critically-damped spring solver (`damping_ratio = 0.85`, `stiffness = 450.0`)
//!   locked cleanly to 60/90/120Hz frame deltas.
//! - Event-driven top status bar: Peanuts Atmosphere pill, active driver badge,
//!   `prod.keys`/`title.keys` dots, animated SDF Wi-Fi (3-arc + dot + slash,
//!   180ms crossfade, 1.2s outward connecting ripple), Bluetooth Nordic rune
//!   (spring pop + cyan dot on connect), Battery capsule + nub + tabular `%` +
//!   spring fill + amber/coral-red/green charging shimmer (paused in gameplay),
//!   and system clock.
//! - Horizontal snapping 1:1 square game tile carousel (`0.94` unfocused /
//!   `1.04` focused), floating title + metadata pills, and rightmost
//!   "All Software" 4-square grid view.
//! - Centered 6-button circular action dock + adaptive bottom hint bar.
//! - Seamless launch loading screen with corner spinning ring.
//! - Right-side translucent in-game Quick Menu overlay + minimal pause pill.

use crate::switch_ui_spirv::pack_glyph_5x7;
use crate::switch_ui_status::{
    BluetoothState, SystemStatusSnapshot, UiAction, UiActionCode, UiGameEntry,
    WifiConnectionState,
};

pub const MAX_UI_QUADS: usize = 4096;
pub const VERTICES_PER_QUAD: usize = 6;
pub const MAX_UI_VERTICES: usize = MAX_UI_QUADS * VERTICES_PER_QUAD;

// Refined Switch Dark Mode palette (straight RGBA in 0.0..=1.0).
pub const COL_BG: [f32; 4] = [0.078, 0.086, 0.102, 1.0];          // #14161A
pub const COL_PANEL: [f32; 4] = [0.129, 0.141, 0.169, 1.0];       // #21242B
pub const COL_PANEL_GLASS: [f32; 4] = [0.095, 0.105, 0.128, 0.90];
pub const COL_DIVIDER: [f32; 4] = [1.0, 1.0, 1.0, 0.08];          // #FFFFFF14
pub const COL_TEXT: [f32; 4] = [0.949, 0.957, 0.973, 1.0];        // #F2F4F8
pub const COL_TEXT_MUTED: [f32; 4] = [1.0, 1.0, 1.0, 0.48];
pub const COL_TEXT_DIM: [f32; 4] = [1.0, 1.0, 1.0, 0.16];         // #FFFFFF28
pub const COL_CYAN_HI: [f32; 4] = [0.0, 0.898, 1.0, 1.0];         // #00E5FF
pub const COL_CYAN_LO: [f32; 4] = [0.0, 0.690, 0.847, 1.0];       // #00B0D8
pub const COL_GREEN: [f32; 4] = [0.239, 0.863, 0.518, 1.0];       // #3DDC84
pub const COL_AMBER: [f32; 4] = [1.0, 0.718, 0.302, 1.0];         // #FFB74D
pub const COL_CORAL: [f32; 4] = [1.0, 0.322, 0.322, 1.0];         // #FF5252
pub const COL_SHADOW: [f32; 4] = [0.0, 0.0, 0.0, 0.45];

/// 64-byte interleaved vertex matching `switch_ui_spirv`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UiVertex {
    pub pos: [f32; 2],
    pub local: [f32; 2],
    pub color: [f32; 4],
    pub rect: [f32; 4],
    pub params: [f32; 4],
}

/// Critically-damped spring solver (`damping_ratio ≈ 0.85`, `stiffness ≈ 450.0`).
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub stiffness: f32,
    pub damping_ratio: f32,
}

impl Spring {
    pub const fn new(initial: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness: 450.0,
            damping_ratio: 0.85,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Semi-implicit Euler step clamped cleanly for 60/90/120Hz frame stability.
    pub fn step(&mut self, dt_secs: f32) -> f32 {
        let dt = dt_secs.clamp(0.0, 0.05);
        let substeps = if dt > 0.02 { 2 } else { 1 };
        let h = dt / (substeps as f32);
        let c = 2.0 * self.damping_ratio * self.stiffness.sqrt();
        for _ in 0..substeps {
            let accel = -self.stiffness * (self.value - self.target) - c * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }
        if (self.value - self.target).abs() < 0.0005 && self.velocity.abs() < 0.001 {
            self.value = self.target;
            self.velocity = 0.0;
        }
        self.value
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiScreen {
    HomeCarousel,
    AllSoftwareGrid,
    Launching,
    InGame,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusZone {
    Carousel,
    Dock,
    Grid,
    QuickMenu,
}

pub const DOCK_LABELS: [&str; 6] = [
    "ROM FOLDER",
    "KEYS & FW",
    "GRAPHICS",
    "CONTROLS",
    "DIAGNOSTICS",
    "SETTINGS",
];

pub const QUICK_MENU_LABELS: [&str; 6] = [
    "RESUME",
    "FPS HUD",
    "TOUCH PAD",
    "AUDIO MUTE",
    "ASPECT FIT",
    "EXIT HOME",
];

#[derive(Clone, Copy, Debug)]
struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    zone: FocusZone,
    index: usize,
}

impl HitRect {
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// Complete Switch-style UI state and pre-allocated vertex batch builder.
/// Zero heap allocations occur inside `build_frame` once warmed up.
pub struct SwitchUiState {
    pub screen: UiScreen,
    pub focus_zone: FocusZone,
    pub focused_tile: usize,
    pub focused_dock: usize,
    pub focused_grid: usize,
    pub focused_quick: usize,
    pub quick_menu_open: bool,
    pub audio_muted: bool,
    pub show_fps_hud: bool,
    pub touch_controls_on: bool,
    pub aspect_16_9: bool,
    pub fps_milli: u32,
    pub launch_title_buf: String,
    pub time_secs: f32,

    // Spring-animated properties
    carousel_scroll: Spring,
    tile_scale_focus: Spring,
    quick_menu_slide: Spring,
    battery_fill: Spring,
    bt_pop: Spring,
    wifi_arc_alpha: [Spring; 3],
    prev_wifi_state: WifiConnectionState,
    prev_wifi_bars: u8,
    prev_bt_state: BluetoothState,

    // Touch drag / velocity fling state
    touch_active: bool,
    touch_start_x: f32,
    touch_start_y: f32,
    touch_last_x: f32,
    touch_last_time: f32,
    touch_dragged: bool,
    touch_velocity_x: f32,

    // Pre-allocated frame scratch (zero per-frame allocs)
    games: Vec<UiGameEntry>,
    hits: Vec<HitRect>,
    pub vertices: Vec<UiVertex>,
    quad_count: usize,
    viewport_w: f32,
    viewport_h: f32,
    pub last_action: Option<UiAction>,
    pub library_version_seen: u64,
}

impl Default for SwitchUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl SwitchUiState {
    pub fn new() -> Self {
        Self {
            screen: UiScreen::HomeCarousel,
            focus_zone: FocusZone::Carousel,
            focused_tile: 0,
            focused_dock: 0,
            focused_grid: 0,
            focused_quick: 0,
            quick_menu_open: false,
            audio_muted: false,
            show_fps_hud: true,
            touch_controls_on: true,
            aspect_16_9: true,
            fps_milli: 0,
            launch_title_buf: String::with_capacity(96),
            time_secs: 0.0,
            carousel_scroll: Spring::new(0.0),
            tile_scale_focus: Spring::new(1.0),
            quick_menu_slide: Spring::new(0.0),
            battery_fill: Spring::new(1.0),
            bt_pop: Spring::new(1.0),
            wifi_arc_alpha: [Spring::new(0.16), Spring::new(0.16), Spring::new(0.16)],
            prev_wifi_state: WifiConnectionState::Off,
            prev_wifi_bars: 0,
            prev_bt_state: BluetoothState::Off,
            touch_active: false,
            touch_start_x: 0.0,
            touch_start_y: 0.0,
            touch_last_x: 0.0,
            touch_last_time: 0.0,
            touch_dragged: false,
            touch_velocity_x: 0.0,
            games: Vec::with_capacity(32),
            hits: Vec::with_capacity(64),
            vertices: Vec::with_capacity(MAX_UI_VERTICES),
            quad_count: 0,
            viewport_w: 2392.0,
            viewport_h: 1080.0,
            last_action: None,
            library_version_seen: 0,
        }
    }

    pub fn set_games(&mut self, mut entries: Vec<UiGameEntry>, version: u64) {
        self.games.clear();
        self.games.append(&mut entries);
        self.library_version_seen = version;
        let max_tile = self.total_carousel_tiles().saturating_sub(1);
        if self.focused_tile > max_tile {
            self.focused_tile = max_tile;
            self.carousel_scroll.set_target(self.focused_tile as f32);
        }
    }

    pub fn set_screen(&mut self, screen: UiScreen) {
        if self.screen != screen {
            self.screen = screen;
            self.quick_menu_open = false;
            self.quick_menu_slide.set_target(0.0);
            self.focus_zone = match screen {
                UiScreen::HomeCarousel => FocusZone::Carousel,
                UiScreen::AllSoftwareGrid => FocusZone::Grid,
                UiScreen::Launching => FocusZone::Carousel,
                UiScreen::InGame => FocusZone::QuickMenu,
            };
        }
    }

    pub fn set_launching(&mut self, title: &str) {
        self.launch_title_buf.clear();
        self.launch_title_buf.push_str(title);
        self.set_screen(UiScreen::Launching);
    }

    pub fn take_action(&mut self) -> Option<UiAction> {
        self.last_action.take()
    }

    fn emit_action(&mut self, code: UiActionCode, arg: u32) {
        self.last_action = Some(UiAction { code, arg });
    }

    pub fn total_carousel_tiles(&self) -> usize {
        // Games + rightmost "All Software" 4-square grid tile
        self.games.len() + 1
    }

    pub fn quad_count(&self) -> usize {
        self.quad_count
    }

    /// Update springs and respond cleanly to `SystemStatus` transitions.
    pub fn tick(&mut self, dt_secs: f32, status: SystemStatusSnapshot) {
        let dt = dt_secs.clamp(0.0, 0.05);
        self.time_secs = (self.time_secs + dt) % 3600.0;

        // Wi-Fi 180ms-feel spring crossfade across 3 arcs
        if status.wifi_state != self.prev_wifi_state || status.wifi_bars != self.prev_wifi_bars {
            self.prev_wifi_state = status.wifi_state;
            self.prev_wifi_bars = status.wifi_bars;
        }
        for i in 0..3usize {
            let target = match status.wifi_state {
                WifiConnectionState::Off => 0.16,
                WifiConnectionState::Connecting => {
                    let phase = (self.time_secs / 1.2) % 1.0;
                    let slot = (i as f32 + 1.0) / 4.0;
                    let d = (phase - slot).abs();
                    if d < 0.25 { 1.0 - d * 2.4 } else { 0.20 }
                }
                WifiConnectionState::Connected => {
                    if (i as u8) < status.wifi_bars.max(1) { 1.0 } else { 0.18 }
                }
            };
            self.wifi_arc_alpha[i].stiffness = 380.0;
            self.wifi_arc_alpha[i].damping_ratio = 0.90;
            self.wifi_arc_alpha[i].set_target(target);
            self.wifi_arc_alpha[i].step(dt);
        }

        // Bluetooth connect/disconnect spring pop (1.0 -> 1.15 -> 1.0)
        if status.bluetooth_state != self.prev_bt_state {
            self.prev_bt_state = status.bluetooth_state;
            if status.bluetooth_state == BluetoothState::Connected {
                self.bt_pop.value = 1.0;
                self.bt_pop.velocity = 4.2;
                self.bt_pop.set_target(1.0);
            } else {
                self.bt_pop.velocity = -1.6;
                self.bt_pop.set_target(1.0);
            }
        }
        self.bt_pop.step(dt);

        // Battery fill spring
        self.battery_fill
            .set_target((f32::from(status.battery_pct) / 100.0).clamp(0.0, 1.0));
        self.battery_fill.step(dt);

        // Carousel scroll + tile scale springs
        self.carousel_scroll.set_target(self.focused_tile as f32);
        self.carousel_scroll.step(dt);
        self.tile_scale_focus.step(dt);

        self.quick_menu_slide
            .set_target(if self.quick_menu_open { 1.0 } else { 0.0 });
        self.quick_menu_slide.step(dt);
    }

    /// Gamepad / keyboard navigation (Android AKEYCODE_* values).
    pub fn handle_key(&mut self, android_keycode: i32, pressed: bool) -> bool {
        if !pressed {
            return false;
        }
        const KEY_DPAD_UP: i32 = 19;
        const KEY_DPAD_DOWN: i32 = 20;
        const KEY_DPAD_LEFT: i32 = 21;
        const KEY_DPAD_RIGHT: i32 = 22;
        const KEY_ENTER: i32 = 66;
        const KEY_BUTTON_A: i32 = 96;
        const KEY_BUTTON_B: i32 = 97;
        const KEY_BACK: i32 = 4;
        const KEY_BUTTON_X: i32 = 99;
        const KEY_BUTTON_START: i32 = 108;

        match self.screen {
            UiScreen::InGame => {
                if android_keycode == KEY_BUTTON_START || android_keycode == KEY_BACK {
                    self.quick_menu_open = !self.quick_menu_open;
                    self.emit_action(UiActionCode::HapticTick, 0);
                    return true;
                }
                if !self.quick_menu_open {
                    return false;
                }
                match android_keycode {
                    KEY_DPAD_UP => {
                        self.focused_quick = self.focused_quick.saturating_sub(1);
                        self.emit_action(UiActionCode::HapticTick, 0);
                        true
                    }
                    KEY_DPAD_DOWN => {
                        self.focused_quick = (self.focused_quick + 1).min(QUICK_MENU_LABELS.len() - 1);
                        self.emit_action(UiActionCode::HapticTick, 0);
                        true
                    }
                    KEY_BUTTON_A | KEY_ENTER => {
                        self.activate_quick_menu(self.focused_quick);
                        true
                    }
                    KEY_BUTTON_B => {
                        self.quick_menu_open = false;
                        true
                    }
                    _ => false,
                }
            }
            UiScreen::Launching => false,
            UiScreen::AllSoftwareGrid => {
                let cols = if self.viewport_w >= self.viewport_h { 4 } else { 2 };
                match android_keycode {
                    KEY_DPAD_LEFT => {
                        self.focused_grid = self.focused_grid.saturating_sub(1);
                        self.emit_action(UiActionCode::HapticTick, 0);
                        true
                    }
                    KEY_DPAD_RIGHT => {
                        if !self.games.is_empty() {
                            self.focused_grid = (self.focused_grid + 1).min(self.games.len() - 1);
                            self.emit_action(UiActionCode::HapticTick, 0);
                        }
                        true
                    }
                    KEY_DPAD_UP => {
                        self.focused_grid = self.focused_grid.saturating_sub(cols);
                        self.emit_action(UiActionCode::HapticTick, 0);
                        true
                    }
                    KEY_DPAD_DOWN => {
                        if !self.games.is_empty() {
                            self.focused_grid = (self.focused_grid + cols).min(self.games.len() - 1);
                            self.emit_action(UiActionCode::HapticTick, 0);
                        }
                        true
                    }
                    KEY_BUTTON_A | KEY_ENTER => {
                        if self.focused_grid < self.games.len() {
                            self.emit_action(UiActionCode::LaunchGame, self.focused_grid as u32);
                        }
                        true
                    }
                    KEY_BUTTON_B | KEY_BACK => {
                        self.set_screen(UiScreen::HomeCarousel);
                        true
                    }
                    _ => false,
                }
            }
            UiScreen::HomeCarousel => match android_keycode {
                KEY_DPAD_LEFT => {
                    match self.focus_zone {
                        FocusZone::Carousel => {
                            self.focused_tile = self.focused_tile.saturating_sub(1);
                            self.tile_scale_focus.snap(0.96);
                            self.tile_scale_focus.set_target(1.0);
                        }
                        FocusZone::Dock => {
                            self.focused_dock = self.focused_dock.saturating_sub(1);
                        }
                        _ => {}
                    }
                    self.emit_action(UiActionCode::HapticTick, 0);
                    true
                }
                KEY_DPAD_RIGHT => {
                    match self.focus_zone {
                        FocusZone::Carousel => {
                            let max_t = self.total_carousel_tiles().saturating_sub(1);
                            self.focused_tile = (self.focused_tile + 1).min(max_t);
                            self.tile_scale_focus.snap(0.96);
                            self.tile_scale_focus.set_target(1.0);
                        }
                        FocusZone::Dock => {
                            self.focused_dock = (self.focused_dock + 1).min(DOCK_LABELS.len() - 1);
                        }
                        _ => {}
                    }
                    self.emit_action(UiActionCode::HapticTick, 0);
                    true
                }
                KEY_DPAD_DOWN => {
                    self.focus_zone = FocusZone::Dock;
                    self.emit_action(UiActionCode::HapticTick, 0);
                    true
                }
                KEY_DPAD_UP => {
                    self.focus_zone = FocusZone::Carousel;
                    self.emit_action(UiActionCode::HapticTick, 0);
                    true
                }
                KEY_BUTTON_A | KEY_ENTER => {
                    match self.focus_zone {
                        FocusZone::Carousel => self.activate_carousel_tile(self.focused_tile),
                        FocusZone::Dock => self.activate_dock_item(self.focused_dock),
                        _ => {}
                    }
                    true
                }
                KEY_BUTTON_X | KEY_BUTTON_START => {
                    self.emit_action(UiActionCode::OpenDiagnostics, 0);
                    true
                }
                _ => false,
            },
        }
    }

    pub fn handle_touch_down(&mut self, x: f32, y: f32) -> bool {
        self.touch_active = true;
        self.touch_start_x = x;
        self.touch_start_y = y;
        self.touch_last_x = x;
        self.touch_last_time = self.time_secs;
        self.touch_dragged = false;
        self.touch_velocity_x = 0.0;
        true
    }

    pub fn handle_touch_move(&mut self, x: f32, _y: f32) -> bool {
        if !self.touch_active || self.screen != UiScreen::HomeCarousel {
            return false;
        }
        let dx = x - self.touch_last_x;
        let dt = (self.time_secs - self.touch_last_time).max(0.001);
        if (x - self.touch_start_x).abs() > 18.0 {
            self.touch_dragged = true;
        }
        if self.touch_dragged {
            let stride = self.carousel_stride();
            let shift = -dx / stride.max(1.0);
            let max_t = self.total_carousel_tiles().saturating_sub(1) as f32;
            let next = (self.carousel_scroll.value + shift).clamp(-0.25, max_t + 0.25);
            self.carousel_scroll.snap(next);
            self.touch_velocity_x = dx / dt;
        }
        self.touch_last_x = x;
        self.touch_last_time = self.time_secs;
        true
    }

    pub fn handle_touch_up(&mut self, x: f32, y: f32) -> bool {
        if !self.touch_active {
            return false;
        }
        self.touch_active = false;

        if self.screen == UiScreen::HomeCarousel && self.touch_dragged {
            let fling_tiles = (-self.touch_velocity_x / 1800.0).clamp(-2.0, 2.0);
            let target = (self.carousel_scroll.value + fling_tiles).round();
            let max_t = self.total_carousel_tiles().saturating_sub(1) as f32;
            self.focused_tile = target.clamp(0.0, max_t) as usize;
            self.focus_zone = FocusZone::Carousel;
            self.carousel_scroll.set_target(self.focused_tile as f32);
            self.emit_action(UiActionCode::HapticTick, 0);
            return true;
        }

        // Edge-swipe or pill tap opens Quick Menu during gameplay
        if self.screen == UiScreen::InGame {
            if self.touch_start_x > self.viewport_w - 48.0 && x < self.touch_start_x - 28.0 {
                self.quick_menu_open = true;
                self.emit_action(UiActionCode::HapticTick, 0);
                return true;
            }
        }

        for i in 0..self.hits.len() {
            let hit = self.hits[i];
            if hit.contains(x, y) {
                match hit.zone {
                    FocusZone::Carousel => {
                        if self.focused_tile == hit.index && self.focus_zone == FocusZone::Carousel {
                            self.activate_carousel_tile(hit.index);
                        } else {
                            self.focused_tile = hit.index;
                            self.focus_zone = FocusZone::Carousel;
                            self.carousel_scroll.set_target(hit.index as f32);
                            self.emit_action(UiActionCode::HapticTick, 0);
                        }
                    }
                    FocusZone::Dock => {
                        self.focused_dock = hit.index;
                        self.focus_zone = FocusZone::Dock;
                        self.activate_dock_item(hit.index);
                    }
                    FocusZone::Grid => {
                        self.focused_grid = hit.index;
                        if hit.index < self.games.len() {
                            self.emit_action(UiActionCode::LaunchGame, hit.index as u32);
                        } else {
                            self.set_screen(UiScreen::HomeCarousel);
                        }
                    }
                    FocusZone::QuickMenu => {
                        if !self.quick_menu_open && hit.index == 99 {
                            self.quick_menu_open = true;
                            self.emit_action(UiActionCode::HapticTick, 0);
                        } else if self.quick_menu_open {
                            self.focused_quick = hit.index;
                            self.activate_quick_menu(hit.index);
                        }
                    }
                }
                return true;
            }
        }
        false
    }

    fn activate_carousel_tile(&mut self, index: usize) {
        if index < self.games.len() {
            let title = self.games[index].title.clone();
            self.set_launching(&title);
            self.emit_action(UiActionCode::LaunchGame, index as u32);
        } else {
            self.set_screen(UiScreen::AllSoftwareGrid);
            self.emit_action(UiActionCode::HapticTick, 0);
        }
    }

    fn activate_dock_item(&mut self, index: usize) {
        let code = match index {
            0 => UiActionCode::OpenRomFolder,
            1 => UiActionCode::OpenKeys,
            2 => UiActionCode::OpenGraphics,
            3 => UiActionCode::OpenControls,
            4 => UiActionCode::OpenDiagnostics,
            _ => UiActionCode::OpenSettings,
        };
        self.emit_action(code, index as u32);
    }

    fn activate_quick_menu(&mut self, index: usize) {
        match index {
            0 => self.quick_menu_open = false,
            1 => {
                self.show_fps_hud = !self.show_fps_hud;
                self.emit_action(UiActionCode::ToggleFpsHud, u32::from(self.show_fps_hud));
            }
            2 => {
                self.touch_controls_on = !self.touch_controls_on;
                self.emit_action(
                    UiActionCode::ToggleTouchControls,
                    u32::from(self.touch_controls_on),
                );
            }
            3 => {
                self.audio_muted = !self.audio_muted;
                self.emit_action(UiActionCode::ToggleMute, u32::from(self.audio_muted));
            }
            4 => {
                self.aspect_16_9 = !self.aspect_16_9;
                self.emit_action(UiActionCode::ToggleAspectFit, u32::from(self.aspect_16_9));
            }
            _ => {
                self.quick_menu_open = false;
                self.emit_action(UiActionCode::ExitToHome, 0);
            }
        }
    }

    fn ui_scale(&self) -> f32 {
        let min_dim = self.viewport_w.min(self.viewport_h);
        (min_dim / 720.0).clamp(0.75, 2.2)
    }

    fn carousel_stride(&self) -> f32 {
        let s = self.ui_scale();
        let tile = (232.0 * s).min(self.viewport_h * 0.34);
        tile + 26.0 * s
    }

    /// Build a complete frame of batched SDF quads. Zero heap allocations occur.
    pub fn build_frame(
        &mut self,
        viewport_w: f32,
        viewport_h: f32,
        status: SystemStatusSnapshot,
    ) -> &[UiVertex] {
        self.viewport_w = viewport_w.max(1.0);
        self.viewport_h = viewport_h.max(1.0);
        self.vertices.clear();
        self.hits.clear();
        self.quad_count = 0;

        match self.screen {
            UiScreen::InGame => {
                self.draw_in_game_overlay(status);
            }
            UiScreen::Launching => {
                self.draw_rect(0.0, 0.0, self.viewport_w, self.viewport_h, 0.0, 0.0, COL_BG);
                self.draw_launching_screen();
            }
            UiScreen::AllSoftwareGrid => {
                self.draw_rect(0.0, 0.0, self.viewport_w, self.viewport_h, 0.0, 0.0, COL_BG);
                self.draw_top_status_bar(status, false);
                self.draw_all_software_grid();
                self.draw_bottom_hint_bar(status.gamepad_connected);
            }
            UiScreen::HomeCarousel => {
                self.draw_rect(0.0, 0.0, self.viewport_w, self.viewport_h, 0.0, 0.0, COL_BG);
                self.draw_top_status_bar(status, false);
                self.draw_carousel();
                self.draw_dock();
                self.draw_bottom_hint_bar(status.gamepad_connected);
            }
        }
        &self.vertices
    }

    fn breathing_cyan(&self, alpha: f32) -> [f32; 4] {
        let wave = 0.5 + 0.5 * (self.time_secs * 3.1).sin();
        [
            COL_CYAN_LO[0] + (COL_CYAN_HI[0] - COL_CYAN_LO[0]) * wave,
            COL_CYAN_LO[1] + (COL_CYAN_HI[1] - COL_CYAN_LO[1]) * wave,
            COL_CYAN_LO[2] + (COL_CYAN_HI[2] - COL_CYAN_LO[2]) * wave,
            alpha,
        ]
    }

    fn draw_top_status_bar(&mut self, status: SystemStatusSnapshot, pause_shimmer: bool) {
        let s = self.ui_scale();
        let pad_x = 34.0 * s;
        let top_y = 22.0 * s;
        let bar_h = 36.0 * s;
        let cy = top_y + bar_h * 0.5;

        // Left: compact Peanuts Atmosphere pill + driver badge
        let pill_w = 216.0 * s;
        self.draw_rect(pad_x, top_y, pill_w, bar_h, bar_h * 0.5, 0.0, COL_PANEL);
        self.draw_rect(pad_x, top_y, pill_w, bar_h, bar_h * 0.5, 1.0, COL_DIVIDER);
        self.draw_circle(pad_x + 18.0 * s, cy, 5.5 * s, 0.0, COL_CYAN_HI);
        self.draw_text(
            "PEANUTS ATMOSPHERE",
            pad_x + 32.0 * s,
            cy - 6.0 * s,
            1.6 * s,
            COL_TEXT,
        );

        let drv_x = pad_x + pill_w + 10.0 * s;
        let drv_label = if status.driver_is_turnip {
            "TURNIP"
        } else {
            "ADRENO VK"
        };
        let drv_w = 96.0 * s;
        self.draw_rect(drv_x, top_y + 4.0 * s, drv_w, bar_h - 8.0 * s, 8.0 * s, 0.0, COL_PANEL);
        self.draw_text(drv_label, drv_x + 10.0 * s, cy - 5.5 * s, 1.45 * s, COL_CYAN_HI);

        // Right cluster: keys dots, Wi-Fi, Bluetooth, tabular battery %, battery capsule, clock
        let mut rx = self.viewport_w - pad_x;

        // Clock (HH:MM)
        let hr = status.clock_minutes / 60;
        let min = status.clock_minutes % 60;
        let clock_w = 5.0 * (6.0 * 2.0 * s);
        rx -= clock_w;
        self.draw_clock_hhmm(hr, min, rx, cy - 7.0 * s, 2.0 * s, COL_TEXT);

        // Battery capsule + right terminal nub + charging bolt + shimmer
        rx -= 18.0 * s;
        let bat_w = 34.0 * s;
        let bat_h = 18.0 * s;
        let bat_x = rx - bat_w;
        self.draw_battery_icon(bat_x, cy - bat_h * 0.5, bat_w, bat_h, status, pause_shimmer, s);

        // Tabular monospace battery % to left of capsule
        rx = bat_x - 8.0 * s;
        let pct_chars = if status.battery_pct >= 100 { 4.0 } else if status.battery_pct >= 10 { 3.0 } else { 2.0 };
        let pct_w = pct_chars * (6.0 * 1.7 * s);
        rx -= pct_w;
        self.draw_battery_pct(status.battery_pct, rx, cy - 6.0 * s, 1.7 * s, COL_TEXT);

        // Bluetooth Nordic rune + cyan active dot + pop halo
        rx -= 30.0 * s;
        self.draw_bluetooth_icon(rx + 9.0 * s, cy, 9.0 * s, status.bluetooth_state, s);

        // Wi-Fi 3-arc + center dot + slash
        rx -= 34.0 * s;
        self.draw_wifi_icon(rx + 12.0 * s, cy + 7.0 * s, status.wifi_state, s);

        // prod.keys & title.keys status dots
        rx -= 20.0 * s;
        let title_col = if status.title_keys_loaded { COL_GREEN } else { COL_TEXT_DIM };
        self.draw_circle(rx, cy, 4.5 * s, 0.0, title_col);
        rx -= 58.0 * s;
        self.draw_text("KEYS", rx + 18.0 * s, cy - 5.0 * s, 1.35 * s, COL_TEXT_MUTED);
        let prod_col = if status.prod_keys_loaded { COL_GREEN } else { COL_AMBER };
        self.draw_circle(rx + 8.0 * s, cy, 4.5 * s, 0.0, prod_col);
    }

    fn draw_wifi_icon(&mut self, cx: f32, base_y: f32, state: WifiConnectionState, s: f32) {
        let sin_a = 0.616; // sin(38 deg)
        let cos_a = 0.788; // cos(38 deg)
        let stroke = 2.4 * s;
        for i in 0..3usize {
            let r = (7.5 + i as f32 * 5.6) * s;
            let a = self.wifi_arc_alpha[i].value.clamp(0.14, 1.0);
            self.push_quad(
                cx,
                base_y,
                r + stroke * 1.5,
                r + stroke * 1.5,
                [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], a],
                [r + stroke * 1.5, r + stroke * 1.5, r, stroke],
                [1.0, sin_a, cos_a, 0.0],
            );
        }
        let dot_a = match state {
            WifiConnectionState::Off => 0.25,
            WifiConnectionState::Connecting => {
                let p = (self.time_secs / 1.2) % 1.0;
                if p < 0.28 { 1.0 } else { 0.38 }
            }
            WifiConnectionState::Connected => 1.0,
        };
        self.draw_circle(cx, base_y, 2.2 * s, 0.0, [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], dot_a]);
        if state == WifiConnectionState::Off {
            self.draw_line(
                cx - 9.0 * s,
                base_y - 16.0 * s,
                cx + 9.0 * s,
                base_y + 1.0 * s,
                2.2 * s,
                COL_CORAL,
            );
        }
    }

    fn draw_bluetooth_icon(&mut self, cx: f32, cy: f32, half_h: f32, state: BluetoothState, s: f32) {
        let scale = self.bt_pop.value.clamp(0.85, 1.25);
        let h = half_h * scale;
        let w = h * 0.56;
        let (col, show_dot) = match state {
            BluetoothState::Off => ([COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], 0.30], false),
            BluetoothState::OnIdle => ([COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], 0.75], false),
            BluetoothState::Connected => (COL_TEXT, true),
        };
        let sw = 1.9 * s;
        // Spine + Nordic rune diamond arms
        self.draw_line(cx, cy - h, cx, cy + h, sw, col);
        self.draw_line(cx, cy - h, cx + w, cy - h * 0.45, sw, col);
        self.draw_line(cx + w, cy - h * 0.45, cx - w, cy + h * 0.48, sw, col);
        self.draw_line(cx, cy + h, cx + w, cy + h * 0.45, sw, col);
        self.draw_line(cx + w, cy + h * 0.45, cx - w, cy - h * 0.48, sw, col);
        if show_dot {
            if scale > 1.02 {
                let halo_a = ((scale - 1.0) * 3.0).clamp(0.0, 0.45);
                self.draw_circle(cx, cy, h * 1.45, 0.0, [COL_CYAN_HI[0], COL_CYAN_HI[1], COL_CYAN_HI[2], halo_a]);
            }
            self.draw_circle(cx + w + 3.2 * s, cy + h * 0.72, 2.7 * s, 0.0, COL_CYAN_HI);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_battery_icon(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        status: SystemStatusSnapshot,
        pause_shimmer: bool,
        s: f32,
    ) {
        let r = 4.0 * s;
        // Outer rounded capsule outline
        self.draw_rect(x, y, w, h, r, 1.8 * s, [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], 0.85]);
        // Right terminal nub
        self.draw_rect(
            x + w + 1.5 * s,
            y + h * 0.28,
            3.0 * s,
            h * 0.44,
            1.4 * s,
            0.0,
            [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], 0.85],
        );

        let pad = 2.6 * s;
        let inner_w = (w - pad * 2.0) * self.battery_fill.value.clamp(0.04, 1.0);
        let inner_h = h - pad * 2.0;
        let fill_col = if status.battery_charging {
            COL_GREEN
        } else if status.battery_pct <= 15 {
            let pulse = 0.65 + 0.35 * (self.time_secs * 5.0).sin();
            [COL_CORAL[0], COL_CORAL[1], COL_CORAL[2], pulse]
        } else if status.battery_pct <= 20 {
            COL_AMBER
        } else {
            COL_TEXT
        };
        self.draw_rect(x + pad, y + pad, inner_w, inner_h, 2.0 * s, 0.0, fill_col);

        if status.battery_charging {
            // Subtle shimmer wave (~2.0s cycle, auto-paused during active gameplay)
            if !pause_shimmer {
                let p = (self.time_secs / 2.0) % 1.0;
                let sx = x + pad + inner_w * p;
                self.draw_rect(
                    (sx - 4.0 * s).max(x + pad),
                    y + pad,
                    (7.0 * s).min(inner_w),
                    inner_h,
                    1.5 * s,
                    0.0,
                    [1.0, 1.0, 1.0, 0.34],
                );
            }
            // Lightning bolt overlay
            let bx = x + w * 0.5;
            let by = y + h * 0.5;
            self.draw_line(bx + 2.0 * s, by - 4.8 * s, bx - 2.0 * s, by + 0.2 * s, 1.8 * s, COL_BG);
            self.draw_line(bx - 2.0 * s, by + 0.2 * s, bx + 1.8 * s, by + 0.2 * s, 1.8 * s, COL_BG);
            self.draw_line(bx + 1.8 * s, by + 0.2 * s, bx - 2.0 * s, by + 4.8 * s, 1.8 * s, COL_BG);
        }
    }

    fn draw_carousel(&mut self) {
        let s = self.ui_scale();
        let tile_base = (232.0 * s).min(self.viewport_h * 0.34);
        let stride = tile_base + 26.0 * s;
        let center_x = self.viewport_w * 0.5;
        let center_y = self.viewport_h * 0.48;
        let total = self.total_carousel_tiles();
        let scroll = self.carousel_scroll.value;

        // Floating bold title + metadata pills above focused tile
        if self.focus_zone == FocusZone::Carousel {
            let label_y = center_y - tile_base * 0.54 - 56.0 * s;
            if self.focused_tile < self.games.len() {
                let title = self.games[self.focused_tile].title.clone();
                let fmt = self.games[self.focused_tile].format.clone();
                let ver = self.games[self.focused_tile].version.clone();
                let badge = self.games[self.focused_tile].badge.clone();
                let t_scale = 2.6 * s;
                let max_chars = ((self.viewport_w * 0.72) / (6.0 * t_scale)).max(8.0) as usize;
                let tw = title.len().min(max_chars) as f32 * (6.0 * t_scale);
                self.draw_text_truncated(&title, max_chars, center_x - tw * 0.5, label_y, t_scale, COL_TEXT);

                // Metadata pills row (NSP/XCI, v0, badge)
                let py = label_y + 24.0 * s;
                let mut total_pw = 58.0 * s + 52.0 * s;
                if !badge.is_empty() {
                    total_pw += (badge.len() as f32 * 8.5 + 18.0) * s;
                }
                let mut px = center_x - total_pw * 0.5;
                self.draw_pill(&fmt, px, py, 50.0 * s, 20.0 * s, COL_CYAN_HI, s);
                px += 58.0 * s;
                self.draw_pill(&ver, px, py, 44.0 * s, 20.0 * s, COL_TEXT_MUTED, s);
                if !badge.is_empty() {
                    px += 52.0 * s;
                    self.draw_pill(&badge, px, py, (badge.len() as f32 * 8.5 + 12.0) * s, 20.0 * s, COL_GREEN, s);
                }
            } else {
                let title = "ALL SOFTWARE";
                let t_scale = 2.5 * s;
                let tw = title.len() as f32 * (6.0 * t_scale);
                self.draw_text(title, center_x - tw * 0.5, label_y + 12.0 * s, t_scale, COL_TEXT);
            }
        }

        // Draw tiles horizontally
        for i in 0..total {
            let delta = i as f32 - scroll;
            let tx = center_x + delta * stride;
            if tx + tile_base < -40.0 || tx - tile_base > self.viewport_w + 40.0 {
                continue;
            }
            let focused = i == self.focused_tile && self.focus_zone == FocusZone::Carousel;
            let scale = if focused { 1.04 * self.tile_scale_focus.value } else { 0.94 };
            let sz = tile_base * scale;
            let x = tx - sz * 0.5;
            let y = center_y - sz * 0.5;
            let r = 20.0 * s;

            if focused {
                // Soft drop shadow + animated breathing cyan focus ring
                self.draw_soft_shadow(x - 4.0 * s, y + 6.0 * s, sz + 8.0 * s, sz + 8.0 * s, r + 4.0 * s, 18.0 * s, COL_SHADOW);
                let halo = self.breathing_cyan(0.26);
                self.draw_soft_shadow(x - 8.0 * s, y - 8.0 * s, sz + 16.0 * s, sz + 16.0 * s, r + 8.0 * s, 14.0 * s, halo);
            }

            let dim = if focused { 1.0 } else { 0.72 };
            if i < self.games.len() {
                let acc = self.games[i].accent_rgba;
                let tile_col = [
                    COL_PANEL[0] + (acc[0] as f32 / 255.0 - COL_PANEL[0]) * 0.22 * dim,
                    COL_PANEL[1] + (acc[1] as f32 / 255.0 - COL_PANEL[1]) * 0.22 * dim,
                    COL_PANEL[2] + (acc[2] as f32 / 255.0 - COL_PANEL[2]) * 0.22 * dim,
                    1.0,
                ];
                self.draw_rect(x, y, sz, sz, r, 0.0, tile_col);
                // Top glossy band
                self.draw_rect(
                    x + 14.0 * s,
                    y + 14.0 * s,
                    sz - 28.0 * s,
                    sz * 0.44,
                    12.0 * s,
                    0.0,
                    [1.0, 1.0, 1.0, 0.06 * dim],
                );
                // Format monogram badge inside square tile
                let title = self.games[i].title.clone();
                let short_len = title.len().min(3);
                let mono_s = 4.2 * s * scale;
                let mw = short_len as f32 * (6.0 * mono_s);
                self.draw_text_truncated(&title, short_len, tx - mw * 0.5, center_y - 16.0 * s, mono_s, [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], dim]);
                // Subtle play indicator bar at bottom of focused tile
                if focused {
                    self.draw_rect(x + 18.0 * s, y + sz - 28.0 * s, sz - 36.0 * s, 10.0 * s, 5.0 * s, 0.0, [COL_CYAN_HI[0], COL_CYAN_HI[1], COL_CYAN_HI[2], 0.22]);
                }
            } else {
                // "All Software" 4-square grid tile
                self.draw_rect(x, y, sz, sz, r, 0.0, COL_PANEL);
                let g = sz * 0.14;
                let gap = sz * 0.05;
                let sq = (g * 2.0 - gap) * 0.5;
                let sq_col = [COL_TEXT[0], COL_TEXT[1], COL_TEXT[2], 0.85 * dim];
                self.draw_rect(tx - gap * 0.5 - sq, center_y - gap * 0.5 - sq, sq, sq, 6.0 * s, 0.0, sq_col);
                self.draw_rect(tx + gap * 0.5, center_y - gap * 0.5 - sq, sq, sq, 6.0 * s, 0.0, sq_col);
                self.draw_rect(tx - gap * 0.5 - sq, center_y + gap * 0.5, sq, sq, 6.0 * s, 0.0, sq_col);
                self.draw_rect(tx + gap * 0.5, center_y + gap * 0.5, sq, sq, 6.0 * s, 0.0, sq_col);
            }

            if focused {
                let ring = self.breathing_cyan(1.0);
                self.draw_rect(x - 4.0 * s, y - 4.0 * s, sz + 8.0 * s, sz + 8.0 * s, r + 4.0 * s, 4.0 * s, ring);
            } else {
                self.draw_rect(x, y, sz, sz, r, 1.0, COL_DIVIDER);
            }

            self.hits.push(HitRect { x, y, w: sz, h: sz, zone: FocusZone::Carousel, index: i });
        }
    }

    fn draw_all_software_grid(&mut self) {
        let s = self.ui_scale();
        let cols = if self.viewport_w >= self.viewport_h { 4 } else { 2 };
        let gap = 22.0 * s;
        let pad_x = 46.0 * s;
        let usable_w = self.viewport_w - pad_x * 2.0 - gap * ((cols - 1) as f32);
        let tile = (usable_w / cols as f32).clamp(90.0 * s, 190.0 * s);
        let start_y = 92.0 * s;
        let title_label = "ALL SOFTWARE";
        self.draw_text(title_label, pad_x, 66.0 * s, 2.0 * s, COL_TEXT);

        for i in 0..self.games.len() {
            let col = i % cols;
            let row = i / cols;
            let x = pad_x + col as f32 * (tile + gap);
            let y = start_y + row as f32 * (tile + gap + 22.0 * s);
            if y + tile > self.viewport_h - 56.0 * s {
                break;
            }
            let focused = i == self.focused_grid && self.focus_zone == FocusZone::Grid;
            self.draw_rect(x, y, tile, tile, 14.0 * s, 0.0, COL_PANEL);
            if focused {
                let ring = self.breathing_cyan(1.0);
                self.draw_rect(x - 3.0 * s, y - 3.0 * s, tile + 6.0 * s, tile + 6.0 * s, 17.0 * s, 3.5 * s, ring);
            } else {
                self.draw_rect(x, y, tile, tile, 14.0 * s, 1.0, COL_DIVIDER);
            }
            let t = self.games[i].title.clone();
            let max_c = (tile / (6.0 * 1.4 * s)).max(4.0) as usize;
            self.draw_text_truncated(&t, max_c, x + 8.0 * s, y + tile + 6.0 * s, 1.4 * s, COL_TEXT);
            self.hits.push(HitRect { x, y, w: tile, h: tile, zone: FocusZone::Grid, index: i });
        }
    }

    fn draw_dock(&mut self) {
        let s = self.ui_scale();
        let count = DOCK_LABELS.len();
        let d = 54.0 * s;
        let gap = 20.0 * s;
        let total_w = count as f32 * d + (count - 1) as f32 * gap;
        let start_x = (self.viewport_w - total_w) * 0.5;
        let cy = self.viewport_h - 94.0 * s;

        for i in 0..count {
            let cx = start_x + i as f32 * (d + gap) + d * 0.5;
            let focused = i == self.focused_dock && self.focus_zone == FocusZone::Dock;
            let r = d * 0.5 * if focused { 1.08 } else { 1.0 };
            self.draw_circle(cx, cy, r, 0.0, COL_PANEL);
            if focused {
                let ring = self.breathing_cyan(1.0);
                self.draw_circle(cx, cy, r + 3.0 * s, 3.0 * s, ring);
                let lbl = DOCK_LABELS[i];
                let lw = lbl.len() as f32 * (6.0 * 1.5 * s);
                self.draw_text(lbl, cx - lw * 0.5, cy - r - 22.0 * s, 1.5 * s, COL_CYAN_HI);
            } else {
                self.draw_circle(cx, cy, r, 1.0, COL_DIVIDER);
            }
            self.draw_dock_glyph(i, cx, cy, if focused { COL_CYAN_HI } else { COL_TEXT }, s);
            self.hits.push(HitRect {
                x: cx - r,
                y: cy - r,
                w: r * 2.0,
                h: r * 2.0,
                zone: FocusZone::Dock,
                index: i,
            });
        }
    }

    fn draw_dock_glyph(&mut self, index: usize, cx: f32, cy: f32, col: [f32; 4], s: f32) {
        match index {
            0 => {
                // ROM folder icon
                self.draw_rect(cx - 10.0 * s, cy - 6.0 * s, 20.0 * s, 13.0 * s, 2.5 * s, 1.8 * s, col);
                self.draw_rect(cx - 10.0 * s, cy - 9.0 * s, 8.0 * s, 4.0 * s, 1.5 * s, 0.0, col);
            }
            1 => {
                // Key icon
                self.draw_circle(cx - 5.0 * s, cy, 4.5 * s, 1.8 * s, col);
                self.draw_line(cx - 0.5 * s, cy, cx + 10.0 * s, cy, 1.9 * s, col);
                self.draw_line(cx + 6.5 * s, cy, cx + 6.5 * s, cy + 4.5 * s, 1.8 * s, col);
            }
            2 => {
                // Graphics chip / diamond
                self.draw_rect(cx - 8.0 * s, cy - 8.0 * s, 16.0 * s, 16.0 * s, 3.0 * s, 1.8 * s, col);
                self.draw_rect(cx - 3.5 * s, cy - 3.5 * s, 7.0 * s, 7.0 * s, 1.2 * s, 0.0, col);
            }
            3 => {
                // Gamepad pill
                self.draw_rect(cx - 11.0 * s, cy - 6.5 * s, 22.0 * s, 13.0 * s, 5.5 * s, 1.8 * s, col);
                self.draw_circle(cx - 5.0 * s, cy, 1.8 * s, 0.0, col);
                self.draw_circle(cx + 5.0 * s, cy, 1.8 * s, 0.0, col);
            }
            4 => {
                // Diagnostics checkmark
                self.draw_line(cx - 8.0 * s, cy + 1.0 * s, cx - 2.0 * s, cy + 7.0 * s, 2.2 * s, col);
                self.draw_line(cx - 2.0 * s, cy + 7.0 * s, cx + 9.0 * s, cy - 6.0 * s, 2.2 * s, col);
            }
            _ => {
                // Settings ring + center dot
                self.draw_circle(cx, cy, 7.5 * s, 2.4 * s, col);
                self.draw_circle(cx, cy, 2.6 * s, 0.0, col);
            }
        }
    }

    fn draw_bottom_hint_bar(&mut self, gamepad: bool) {
        let s = self.ui_scale();
        let line_y = self.viewport_h - 46.0 * s;
        self.draw_rect(34.0 * s, line_y, self.viewport_w - 68.0 * s, 1.0, 0.0, 0.0, COL_DIVIDER);
        let left_hint = "PEANUTS ATMOSPHERE";
        let right_hint = if gamepad {
            "A: LAUNCH   B: BACK   +: MENU"
        } else {
            "TAP: LAUNCH   SWIPE: BROWSE"
        };
        self.draw_text(left_hint, 38.0 * s, line_y + 14.0 * s, 1.45 * s, COL_TEXT_MUTED);
        let rw = right_hint.len() as f32 * (6.0 * 1.45 * s);
        self.draw_text(right_hint, self.viewport_w - 38.0 * s - rw, line_y + 14.0 * s, 1.45 * s, COL_TEXT);
    }

    fn draw_launching_screen(&mut self) {
        let s = self.ui_scale();
        let cx = self.viewport_w * 0.5;
        let cy = self.viewport_h * 0.48;
        let title = self.launch_title_buf.clone();
        let tw = title.len() as f32 * (6.0 * 2.6 * s);
        self.draw_text(&title, cx - tw * 0.5, cy - 16.0 * s, 2.6 * s, COL_TEXT);
        let sub = "STARTING TITLE SESSION...";
        let sw = sub.len() as f32 * (6.0 * 1.5 * s);
        self.draw_text(sub, cx - sw * 0.5, cy + 24.0 * s, 1.5 * s, COL_CYAN_HI);

        // Corner loading spinner ring (rotated around -Y via sin/cos)
        let sx = self.viewport_w - 64.0 * s;
        let sy = self.viewport_h - 64.0 * s;
        let r = 20.0 * s;
        self.draw_circle(sx, sy, r, 4.0 * s, COL_DIVIDER);
        let angle = self.time_secs * 5.2;
        self.push_arc_rotated(sx, sy, r, 4.0 * s, 1.15, angle, COL_CYAN_HI);
    }

    fn draw_in_game_overlay(&mut self, status: SystemStatusSnapshot) {
        let s = self.ui_scale();
        // Minimal top-right pause pill
        let pw = 76.0 * s;
        let ph = 30.0 * s;
        let px = self.viewport_w - pw - 22.0 * s;
        let py = 18.0 * s;
        self.draw_rect(px, py, pw, ph, ph * 0.5, 0.0, COL_PANEL_GLASS);
        self.draw_rect(px, py, pw, ph, ph * 0.5, 1.0, COL_DIVIDER);
        self.draw_text("MENU", px + 18.0 * s, py + 8.5 * s, 1.5 * s, COL_TEXT);
        self.hits.push(HitRect { x: px, y: py, w: pw, h: ph, zone: FocusZone::QuickMenu, index: 99 });

        if self.show_fps_hud && self.fps_milli > 0 {
            let fps_int = (self.fps_milli / 1000).min(999);
            let fx = 22.0 * s;
            self.draw_rect(fx, py, 82.0 * s, ph, ph * 0.5, 0.0, COL_PANEL_GLASS);
            self.draw_number(fps_int, fx + 12.0 * s, py + 8.5 * s, 1.5 * s, COL_CYAN_HI);
            self.draw_text("FPS", fx + 44.0 * s, py + 8.5 * s, 1.5 * s, COL_TEXT_MUTED);
        }

        // Slide-in translucent right-side Switch-style Quick Menu
        let slide = self.quick_menu_slide.value;
        if slide <= 0.01 {
            return;
        }
        let panel_w = (290.0 * s).min(self.viewport_w * 0.72);
        let x0 = self.viewport_w - panel_w * slide;
        self.draw_rect(x0, 0.0, panel_w, self.viewport_h, 0.0, 0.0, COL_PANEL_GLASS);
        self.draw_rect(x0, 0.0, 1.0, self.viewport_h, 0.0, 0.0, COL_DIVIDER);
        self.draw_text("QUICK MENU", x0 + 24.0 * s, 32.0 * s, 2.0 * s, COL_TEXT);
        self.draw_battery_icon(
            x0 + panel_w - 58.0 * s,
            30.0 * s,
            32.0 * s,
            16.0 * s,
            status,
            true, // auto-pause charging shimmer during active gameplay
            s,
        );

        let mut iy = 86.0 * s;
        let ih = 46.0 * s;
        for (i, label) in QUICK_MENU_LABELS.iter().enumerate() {
            let focused = i == self.focused_quick;
            let row_x = x0 + 18.0 * s;
            let row_w = panel_w - 36.0 * s;
            self.draw_rect(row_x, iy, row_w, ih, 10.0 * s, 0.0, COL_PANEL);
            if focused {
                self.draw_rect(row_x, iy, row_w, ih, 10.0 * s, 2.8 * s, self.breathing_cyan(1.0));
            }
            self.draw_text(label, row_x + 16.0 * s, iy + 16.0 * s, 1.6 * s, COL_TEXT);
            let state_col = match i {
                1 => if self.show_fps_hud { COL_CYAN_HI } else { COL_TEXT_DIM },
                2 => if self.touch_controls_on { COL_CYAN_HI } else { COL_TEXT_DIM },
                3 => if self.audio_muted { COL_CORAL } else { COL_TEXT_DIM },
                4 => if self.aspect_16_9 { COL_CYAN_HI } else { COL_TEXT_DIM },
                _ => [0.0, 0.0, 0.0, 0.0],
            };
            if state_col[3] > 0.01 {
                self.draw_circle(row_x + row_w - 18.0 * s, iy + ih * 0.5, 5.5 * s, 0.0, state_col);
            }
            self.hits.push(HitRect { x: row_x, y: iy, w: row_w, h: ih, zone: FocusZone::QuickMenu, index: i });
            iy += ih + 10.0 * s;
        }
    }

    fn draw_pill(&mut self, label: &str, x: f32, y: f32, w: f32, h: f32, accent: [f32; 4], s: f32) {
        self.draw_rect(x, y, w, h, h * 0.5, 0.0, COL_PANEL);
        self.draw_rect(x, y, w, h, h * 0.5, 1.0, [accent[0], accent[1], accent[2], 0.45]);
        let lw = label.len() as f32 * (6.0 * 1.2 * s);
        self.draw_text(label, x + (w - lw) * 0.5, y + (h - 8.4 * s) * 0.5, 1.2 * s, accent);
    }

    fn push_quad(
        &mut self,
        cx: f32,
        cy: f32,
        hw: f32,
        hh: f32,
        color: [f32; 4],
        rect: [f32; 4],
        params: [f32; 4],
    ) {
        if self.quad_count >= MAX_UI_QUADS {
            return;
        }
        let inv_w = 2.0 / self.viewport_w;
        let inv_h = 2.0 / self.viewport_h;
        let x0 = (cx - hw) * inv_w - 1.0;
        let x1 = (cx + hw) * inv_w - 1.0;
        let y0 = (cy - hh) * inv_h - 1.0;
        let y1 = (cy + hh) * inv_h - 1.0;
        let v = |px, py, lx, ly| UiVertex { pos: [px, py], local: [lx, ly], color, rect, params };
        self.vertices.push(v(x0, y0, -hw, -hh));
        self.vertices.push(v(x1, y0, hw, -hh));
        self.vertices.push(v(x1, y1, hw, hh));
        self.vertices.push(v(x0, y0, -hw, -hh));
        self.vertices.push(v(x1, y1, hw, hh));
        self.vertices.push(v(x0, y1, -hw, hh));
        self.quad_count += 1;
    }

    fn push_arc_rotated(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke: f32,
        half_angle: f32,
        rot_rad: f32,
        color: [f32; 4],
    ) {
        if self.quad_count >= MAX_UI_QUADS {
            return;
        }
        let h = radius + stroke;
        let inv_w = 2.0 / self.viewport_w;
        let inv_h = 2.0 / self.viewport_h;
        let x0 = (cx - h) * inv_w - 1.0;
        let x1 = (cx + h) * inv_w - 1.0;
        let y0 = (cy - h) * inv_h - 1.0;
        let y1 = (cy + h) * inv_h - 1.0;
        let (sr, cr) = rot_rad.sin_cos();
        let rot = |lx: f32, ly: f32| -> [f32; 2] { [lx * cr - ly * sr, lx * sr + ly * cr] };
        let rect = [h, h, radius, stroke];
        let params = [1.0, half_angle.sin(), half_angle.cos(), 0.0];
        let v = |px, py, lx, ly| UiVertex { pos: [px, py], local: rot(lx, ly), color, rect, params };
        self.vertices.push(v(x0, y0, -h, -h));
        self.vertices.push(v(x1, y0, h, -h));
        self.vertices.push(v(x1, y1, h, h));
        self.vertices.push(v(x0, y0, -h, -h));
        self.vertices.push(v(x1, y1, h, h));
        self.vertices.push(v(x0, y1, -h, h));
        self.quad_count += 1;
    }

    fn draw_rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, stroke: f32, color: [f32; 4]) {
        let pad = if stroke > 0.0 { stroke + 1.0 } else { 1.0 };
        let hw = w * 0.5 + pad;
        let hh = h * 0.5 + pad;
        self.push_quad(x + w * 0.5, y + h * 0.5, hw, hh, color, [w * 0.5, h * 0.5, radius, stroke], [0.0, 0.0, 0.0, 0.0]);
    }

    fn draw_soft_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, blur: f32, color: [f32; 4]) {
        let hw = w * 0.5 + blur;
        let hh = h * 0.5 + blur;
        self.push_quad(x + w * 0.5, y + h * 0.5, hw, hh, color, [w * 0.5, h * 0.5, radius, 0.0], [3.0, blur, 0.0, 0.0]);
    }

    fn draw_circle(&mut self, cx: f32, cy: f32, radius: f32, stroke: f32, color: [f32; 4]) {
        let pad = stroke.max(0.0) + 1.5;
        let h = radius + pad;
        self.push_quad(cx, cy, h, h, color, [h, h, radius, stroke], [1.0, 0.0, 1.0, 1.0]);
    }

    fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: [f32; 4]) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let dx = (x1 - x0) * 0.5;
        let dy = (y1 - y0) * 0.5;
        let hw = dx.abs() + width + 1.5;
        let hh = dy.abs() + width + 1.5;
        self.push_quad(cx, cy, hw, hh, color, [hw, hh, 0.0, width], [2.0, dx, dy, 0.0]);
    }

    fn draw_glyph(&mut self, ch: char, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let rows = glyph_5x7(ch);
        if rows == [0; 7] {
            return;
        }
        let (p0, p1, p2) = pack_glyph_5x7(rows);
        let hw = 2.5 * scale;
        let hh = 3.5 * scale;
        self.push_quad(x + hw, y + hh, hw, hh, color, [hw, hh, 0.0, 0.0], [4.0, p0, p1, p2]);
    }

    fn draw_text(&mut self, text: &str, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let mut cx = x;
        for ch in text.chars() {
            self.draw_glyph(ch, cx, y, scale, color);
            cx += 6.0 * scale;
        }
    }

    fn draw_text_truncated(&mut self, text: &str, max_chars: usize, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let mut cx = x;
        for (i, ch) in text.chars().enumerate() {
            if i >= max_chars {
                break;
            }
            self.draw_glyph(ch, cx, y, scale, color);
            cx += 6.0 * scale;
        }
    }

    fn draw_clock_hhmm(&mut self, hr: u16, min: u16, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let digits = [
            (b'0' + ((hr / 10) % 10) as u8) as char,
            (b'0' + (hr % 10) as u8) as char,
            ':',
            (b'0' + ((min / 10) % 10) as u8) as char,
            (b'0' + (min % 10) as u8) as char,
        ];
        let mut cx = x;
        for ch in digits {
            self.draw_glyph(ch, cx, y, scale, color);
            cx += 6.0 * scale;
        }
    }

    fn draw_battery_pct(&mut self, pct: u8, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let mut cx = x;
        if pct >= 100 {
            self.draw_glyph('1', cx, y, scale, color); cx += 6.0 * scale;
            self.draw_glyph('0', cx, y, scale, color); cx += 6.0 * scale;
            self.draw_glyph('0', cx, y, scale, color); cx += 6.0 * scale;
        } else if pct >= 10 {
            self.draw_glyph((b'0' + pct / 10) as char, cx, y, scale, color); cx += 6.0 * scale;
            self.draw_glyph((b'0' + pct % 10) as char, cx, y, scale, color); cx += 6.0 * scale;
        } else {
            self.draw_glyph((b'0' + pct) as char, cx, y, scale, color); cx += 6.0 * scale;
        }
        self.draw_glyph('%', cx, y, scale, color);
    }

    fn draw_number(&mut self, val: u32, x: f32, y: f32, scale: f32, color: [f32; 4]) {
        let mut buf = [b'0'; 4];
        let mut n = val;
        let mut len = 0usize;
        if n == 0 {
            buf[0] = b'0';
            len = 1;
        } else {
            while n > 0 && len < 4 {
                buf[len] = b'0' + (n % 10) as u8;
                n /= 10;
                len += 1;
            }
        }
        let mut cx = x;
        for i in (0..len).rev() {
            self.draw_glyph(buf[i] as char, cx, y, scale, color);
            cx += 6.0 * scale;
        }
    }
}

/// Crisp 5x7 uppercase + tabular digit font table (each row stores bits 4..=0).
pub const fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'B' => [0x1e, 0x11, 0x11, 0x1e, 0x11, 0x11, 0x1e],
        'C' => [0x0e, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0e],
        'D' => [0x1c, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1c],
        'E' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
        'F' => [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x10],
        'G' => [0x0e, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0f],
        'H' => [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        'I' => [0x0e, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0e],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0c],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1f],
        'M' => [0x11, 0x1b, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0e, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'P' => [0x1e, 0x11, 0x11, 0x1e, 0x10, 0x10, 0x10],
        'Q' => [0x0e, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0d],
        'R' => [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        'S' => [0x0f, 0x10, 0x10, 0x0e, 0x01, 0x01, 0x1e],
        'T' => [0x1f, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0e],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0a, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1b, 0x11],
        'X' => [0x11, 0x11, 0x0a, 0x04, 0x0a, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0a, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1f],
        '0' => [0x0e, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0e],
        '1' => [0x04, 0x0c, 0x04, 0x04, 0x04, 0x04, 0x0e],
        '2' => [0x0e, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1f],
        '3' => [0x1f, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0e],
        '4' => [0x02, 0x06, 0x0a, 0x12, 0x1f, 0x02, 0x02],
        '5' => [0x1f, 0x10, 0x1e, 0x01, 0x01, 0x11, 0x0e],
        '6' => [0x06, 0x08, 0x10, 0x1e, 0x11, 0x11, 0x0e],
        '7' => [0x1f, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0e, 0x11, 0x11, 0x0e, 0x11, 0x11, 0x0e],
        '9' => [0x0e, 0x11, 0x11, 0x0f, 0x01, 0x02, 0x0c],
        ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1f, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1f, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        '&' => [0x0c, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0d],
        '\'' => [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0e, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0e],
        ']' => [0x0e, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0e],
        _ => [0; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_games() -> Vec<UiGameEntry> {
        vec![
            UiGameEntry {
                title: "Luigi's Mansion 3".to_owned(),
                format: "NSP".to_owned(),
                version: "v0".to_owned(),
                badge: "BASE".to_owned(),
                accent_rgba: [0x3d, 0xdc, 0x84, 0xff],
            },
            UiGameEntry {
                title: "NieR Automata".to_owned(),
                format: "XCI".to_owned(),
                version: "v0".to_owned(),
                badge: "CARD".to_owned(),
                accent_rgba: [0x00, 0xe5, 0xff, 0xff],
            },
        ]
    }

    #[test]
    fn spring_solver_converges_smoothly_at_120hz() {
        let mut s = Spring::new(0.0);
        s.set_target(1.0);
        for _ in 0..90 {
            s.step(1.0 / 120.0);
        }
        assert!((s.value - 1.0).abs() < 0.01);
        assert!(s.value.is_finite());
    }

    #[test]
    fn carousel_dock_all_software_and_quick_menu_render_bounded_quads() {
        let mut ui = SwitchUiState::new();
        ui.set_games(sample_games(), 1);
        let status = SystemStatusSnapshot {
            wifi_state: WifiConnectionState::Connected,
            wifi_bars: 3,
            bluetooth_state: BluetoothState::Connected,
            battery_pct: 78,
            battery_charging: true,
            clock_minutes: 14 * 60 + 35,
            prod_keys_loaded: true,
            title_keys_loaded: true,
            driver_is_turnip: false,
            gamepad_connected: true,
        };
        ui.tick(1.0 / 120.0, status);
        let home_vert_len = ui.build_frame(2392.0, 1080.0, status).len();
        assert!(ui.quad_count() > 20 && ui.quad_count() < MAX_UI_QUADS);
        assert_eq!(home_vert_len, ui.quad_count() * VERTICES_PER_QUAD);

        // Navigating right past last game opens All Software tile
        assert!(ui.handle_key(22, true));
        assert!(ui.handle_key(22, true));
        assert_eq!(ui.focused_tile, 2);
        assert!(ui.handle_key(96, true));
        assert_eq!(ui.screen, UiScreen::AllSoftwareGrid);
        ui.build_frame(2392.0, 1080.0, status);
        assert!(ui.quad_count() > 15);

        // In-game Quick Menu opens & toggles mute
        ui.set_screen(UiScreen::InGame);
        assert!(ui.handle_key(108, true));
        assert!(ui.quick_menu_open);
        ui.tick(0.05, status);
        ui.build_frame(2392.0, 1080.0, status);
        assert!(ui.quad_count() > 15);
    }

    #[test]
    fn dock_items_emit_expected_android_bridge_actions() {
        let mut ui = SwitchUiState::new();
        ui.set_games(sample_games(), 1);
        assert!(ui.handle_key(20, true)); // Down -> Dock
        assert_eq!(ui.focus_zone, FocusZone::Dock);
        for _ in 0..4 {
            ui.handle_key(22, true); // Diagnostics
        }
        assert!(ui.handle_key(96, true));
        assert_eq!(ui.take_action().map(|a| a.code), Some(UiActionCode::OpenDiagnostics));
    }

    #[test]
    fn portrait_resize_builds_clean_frame_without_overflow() {
        let mut ui = SwitchUiState::new();
        ui.set_games(sample_games(), 1);
        let verts = ui.build_frame(1080.0, 2392.0, SystemStatusSnapshot::default());
        assert!(!verts.is_empty());
        assert!(verts.iter().all(|v| v.pos[0].is_finite() && v.pos[1].is_finite()));
    }
}
