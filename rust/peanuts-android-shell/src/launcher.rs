//! Rust-owned launcher state and game-library discovery.
//!
//! This module is platform-independent so the selection policy is testable on
//! the host. Android presentation is handled by the NativeActivity shell.
//! SAF/content-URI acquisition is intentionally not implemented here: the
//! current app contract forbids application JNI calls.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const MAXIMUM_LIBRARY_ENTRIES: usize = 128;
pub const MAXIMUM_DISPLAY_NAME_BYTES: usize = 160;
pub const LAUNCHER_FPS_DEFAULT: u32 = 60;
pub const LAUNCHER_FPS_LOW: u32 = 30;
pub const LAUNCHER_FPS_HIGH: u32 = 60;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TitleContainer {
    Nsp,
    Xci,
}

impl TitleContainer {
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "nsp" => Some(Self::Nsp),
            "xci" => Some(Self::Xci),
            _ => None,
        }
    }

    pub const fn can_launch_with_current_loader(self) -> bool {
        matches!(self, Self::Nsp | Self::Xci)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GameLibraryEntry {
    pub path: PathBuf,
    pub display_name: String,
    pub file_size_bytes: u64,
    pub container: TitleContainer,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryError {
    DirectoryUnavailable,
    AllocationFailure,
    EntryLimitExceeded,
}

impl From<io::Error> for LibraryError {
    fn from(_: io::Error) -> Self {
        Self::DirectoryUnavailable
    }
}

/// Discover only regular NSP/XCI files immediately inside the selected
/// library directory. Symlinks and nested directories are ignored so a
/// library scan cannot escape its configured root.
pub fn scan_game_library(directory: &Path) -> Result<Vec<GameLibraryEntry>, LibraryError> {
    let entries = fs::read_dir(directory).map_err(|_| LibraryError::DirectoryUnavailable)?;
    let mut games = Vec::new();
    games.try_reserve(MAXIMUM_LIBRARY_ENTRIES)
        .map_err(|_| LibraryError::AllocationFailure)?;

    for item in entries {
        let item = item.map_err(|_| LibraryError::DirectoryUnavailable)?;
        let file_type = item.file_type().map_err(|_| LibraryError::DirectoryUnavailable)?;
        if !file_type.is_file() {
            continue;
        }

        let path = item.path();
        let Some(container) = TitleContainer::from_path(&path) else {
            continue;
        };
        if games.len() >= MAXIMUM_LIBRARY_ENTRIES {
            return Err(LibraryError::EntryLimitExceeded);
        }

        let file_name = item.file_name();
        let display_name = file_name.to_string_lossy();
        let display_name = bounded_display_name(&display_name);
        let metadata = item.metadata().map_err(|_| LibraryError::DirectoryUnavailable)?;
        games.push(GameLibraryEntry {
            path,
            display_name,
            file_size_bytes: metadata.len(),
            container,
        });
    }

    games.sort_by(|left, right| {
        left.display_name.to_ascii_lowercase()
            .cmp(&right.display_name.to_ascii_lowercase())
    });
    Ok(games)
}

fn bounded_display_name(value: &str) -> String {
    let mut end = value.len().min(MAXIMUM_DISPLAY_NAME_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LauncherAction {
    None,
    Select(usize),
    LaunchSelected,
    ToggleFrameRate,
    RefreshLibrary,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Viewport16x9 {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Viewport16x9 {
    /// Return a centered 16:9 content rectangle without stretching the UI.
    pub fn fit(surface_width: u32, surface_height: u32) -> Option<Self> {
        if surface_width == 0 || surface_height == 0 {
            return None;
        }

        let surface_wide = u64::from(surface_width) * 9;
        let surface_tall = u64::from(surface_height) * 16;
        if surface_wide > surface_tall {
            let width = u32::try_from(u64::from(surface_height) * 16 / 9).ok()?;
            Some(Self {
                x: (surface_width - width) / 2,
                y: 0,
                width,
                height: surface_height,
            })
        } else {
            let height = u32::try_from(u64::from(surface_width) * 9 / 16).ok()?;
            Some(Self {
                x: 0,
                y: (surface_height - height) / 2,
                width: surface_width,
                height,
            })
        }
    }

    pub fn map_touch_to_1280x720(
        self,
        x: f32,
        y: f32,
    ) -> Option<(u32, u32)> {
        if !x.is_finite() || !y.is_finite() || self.width == 0 || self.height == 0 {
            return None;
        }
        let local_x = x - self.x as f32;
        let local_y = y - self.y as f32;
        if local_x < 0.0 || local_y < 0.0
            || local_x >= self.width as f32
            || local_y >= self.height as f32
        {
            return None;
        }
        Some((
            (local_x * 1280.0 / self.width as f32) as u32,
            (local_y * 720.0 / self.height as f32) as u32,
        ))
    }
}

#[derive(Clone, Debug)]
pub struct LauncherState {
    pub library_directory: PathBuf,
    games: Vec<GameLibraryEntry>,
    selected_index: usize,
    target_fps: u32,
    status: String,
}

impl LauncherState {
    pub fn new(library_directory: PathBuf) -> Self {
        Self {
            library_directory,
            games: Vec::new(),
            selected_index: 0,
            target_fps: LAUNCHER_FPS_DEFAULT,
            status: String::from("Place NSP/XCI files in the games folder."),
        }
    }

    pub fn scan(&mut self) -> Result<usize, LibraryError> {
        let games = scan_game_library(&self.library_directory)?;
        self.games = games;
        self.selected_index = self.selected_index.min(self.games.len().saturating_sub(1));
        self.status = if self.games.is_empty() {
            String::from("No games found. Add an NSP or XCI file to the games folder.")
        } else {
            format!("{} game package(s) found.", self.games.len())
        };
        Ok(self.games.len())
    }

    pub fn games(&self) -> &[GameLibraryEntry] {
        &self.games
    }

    pub fn selected_index(&self) -> usize {
        self.selected_index
    }

    pub fn selected_game(&self) -> Option<&GameLibraryEntry> {
        self.games.get(self.selected_index)
    }

    pub fn target_fps(&self) -> u32 {
        self.target_fps
    }

    pub fn set_target_fps(&mut self, fps: u32) -> bool {
        if !matches!(fps, LAUNCHER_FPS_LOW | LAUNCHER_FPS_HIGH) {
            return false;
        }
        self.target_fps = fps;
        true
    }

    pub fn toggle_target_fps(&mut self) -> u32 {
        self.target_fps = if self.target_fps == LAUNCHER_FPS_HIGH {
            LAUNCHER_FPS_LOW
        } else {
            LAUNCHER_FPS_HIGH
        };
        self.target_fps
    }

    pub fn select(&mut self, index: usize) -> bool {
        if index >= self.games.len() {
            return false;
        }
        self.selected_index = index;
        true
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.games.is_empty() {
            self.selected_index = 0;
            return;
        }
        let count = self.games.len() as isize;
        let current = self.selected_index as isize;
        self.selected_index = (current + delta).rem_euclid(count) as usize;
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Map taps in the fixed 1280×720 launcher design to navigation actions.
    /// The FPS control is always available; game rows select or launch on a
    /// second tap handled by the shell.
    pub fn action_at_design_point(&self, x: u32, y: u32) -> LauncherAction {
        if (1050..=1240).contains(&x) && (24..=88).contains(&y) {
            return LauncherAction::ToggleFrameRate;
        }
        if (1030..=1240).contains(&x) && (620..=690).contains(&y) {
            return LauncherAction::RefreshLibrary;
        }
        if (120..=1000).contains(&x) && (160..=600).contains(&y) {
            let index = ((y - 160) / 64) as usize;
            if index < self.games.len() {
                return if index == self.selected_index {
                    LauncherAction::LaunchSelected
                } else {
                    LauncherAction::Select(index)
                };
            }
        }
        if (1030..=1240).contains(&x) && (520..=600).contains(&y) {
            return LauncherAction::LaunchSelected;
        }
        LauncherAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("peanuts-launcher-{suffix}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_finds_regular_nsp_and_xci_files_and_sorts_both_as_launchable_packages() {
        let directory = TestDirectory::new();
        fs::write(directory.path().join("Zelda.NSP"), b"nsp").unwrap();
        fs::write(directory.path().join("mario.xci"), b"xci").unwrap();
        fs::write(directory.path().join("notes.txt"), b"text").unwrap();
        fs::create_dir(directory.path().join("folder.nsp")).unwrap();

        let games = scan_game_library(directory.path()).unwrap();
        assert_eq!(games.len(), 2);
        assert_eq!(games[0].display_name, "mario.xci");
        assert_eq!(games[0].container, TitleContainer::Xci);
        assert_eq!(games[1].container, TitleContainer::Nsp);
        assert!(games[1].container.can_launch_with_current_loader());
        assert!(games[0].container.can_launch_with_current_loader());
    }

    #[test]
    fn missing_library_directory_returns_a_recoverable_error() {
        let directory = TestDirectory::new();
        assert_eq!(
            scan_game_library(&directory.path().join("missing")),
            Err(LibraryError::DirectoryUnavailable),
        );
    }

    #[test]
    fn selection_wraps_and_rejects_out_of_range_indices() {
        let directory = TestDirectory::new();
        fs::write(directory.path().join("a.nsp"), b"a").unwrap();
        fs::write(directory.path().join("b.nsp"), b"b").unwrap();
        let mut launcher = LauncherState::new(directory.path().to_owned());
        launcher.scan().unwrap();
        assert!(launcher.select(1));
        assert!(!launcher.select(2));
        launcher.move_selection(1);
        assert_eq!(launcher.selected_index(), 0);
        launcher.move_selection(-1);
        assert_eq!(launcher.selected_index(), 1);
    }

    #[test]
    fn only_native_30_and_60_fps_modes_are_accepted() {
        let mut launcher = LauncherState::new(PathBuf::new());
        assert_eq!(launcher.target_fps(), 60);
        assert!(launcher.set_target_fps(30));
        assert_eq!(launcher.toggle_target_fps(), 60);
        assert!(!launcher.set_target_fps(90));
        assert!(!launcher.set_target_fps(120));
        assert_eq!(launcher.target_fps(), 60);
    }

    #[test]
    fn viewport_is_centered_and_preserves_sixteen_to_nine() {
        let wide = Viewport16x9::fit(2400, 1080).unwrap();
        assert_eq!((wide.width, wide.height), (1920, 1080));
        assert_eq!(wide.x, 240);
        let tall = Viewport16x9::fit(1080, 2400).unwrap();
        assert_eq!((tall.width, tall.height), (1080, 607));
        assert!(Viewport16x9::fit(0, 2400).is_none());
    }

    #[test]
    fn touch_mapping_rejects_letterbox_taps() {
        let viewport = Viewport16x9::fit(2400, 1080).unwrap();
        assert_eq!(viewport.map_touch_to_1280x720(100.0, 500.0), None);
        assert_eq!(viewport.map_touch_to_1280x720(240.0, 0.0), Some((0, 0)));
        assert_eq!(viewport.map_touch_to_1280x720(2160.0, 1080.0), None);
    }

    #[test]
    fn touch_actions_support_fps_selection_refresh_and_title_selection() {
        let mut launcher = LauncherState::new(PathBuf::new());
        launcher.games.push(GameLibraryEntry {
            path: PathBuf::from("game.nsp"),
            display_name: String::from("game.nsp"),
            file_size_bytes: 12,
            container: TitleContainer::Nsp,
        });
        assert_eq!(launcher.action_at_design_point(1100, 50), LauncherAction::ToggleFrameRate);
        assert_eq!(launcher.action_at_design_point(1100, 650), LauncherAction::RefreshLibrary);
        assert_eq!(launcher.action_at_design_point(200, 180), LauncherAction::LaunchSelected);
        assert_eq!(launcher.action_at_design_point(200, 240), LauncherAction::None);
    }
}
