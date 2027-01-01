//! Rust-native filesystem browser and private key/content registry.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const MAX_BROWSER_ENTRIES: usize = 8192;
pub const MAX_KEY_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserMode { GameFolder, ProdKeys, TitleKeys, UpdatePackage, DlcPackage }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentKind { Update, Dlc }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_directory: bool,
}

impl BrowserMode {
    fn accepts_file(self, path: &Path) -> bool {
        match self {
            Self::GameFolder => false,
            Self::ProdKeys | Self::TitleKeys => path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("keys")),
            Self::UpdatePackage | Self::DlcPackage => is_supported_package_path(path),
        }
    }
}

pub fn is_supported_package_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("nsp") || ext.eq_ignore_ascii_case("xci")
    })
}

pub fn shared_storage_root() -> PathBuf {
    PathBuf::from("/storage/emulated/0")
}

pub fn shared_storage_is_accessible() -> bool {
    fs::read_dir(shared_storage_root()).is_ok()
}

pub fn list_browser_entries(directory: &Path, mode: BrowserMode) -> io::Result<Vec<BrowserEntry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(directory)? {
        let item = match item { Ok(item) => item, Err(_) => continue };
        if entries.len() >= MAX_BROWSER_ENTRIES { break; }
        let file_type = match item.file_type() { Ok(kind) => kind, Err(_) => continue };
        if file_type.is_symlink() { continue; }
        let path = item.path();
        let is_directory = file_type.is_dir();
        if !is_directory && !mode.accepts_file(&path) { continue; }
        entries.push(BrowserEntry {
            name: item.file_name().to_string_lossy().into_owned(),
            path,
            is_directory,
        });
    }
    entries.sort_by(|a, b| b.is_directory.cmp(&a.is_directory)
        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())));
    Ok(entries)
}


/// Clamp the visible browser window after a scroll gesture or keyboard page move.
pub fn clamp_browser_scroll_offset(
    current_offset: usize,
    delta_rows: isize,
    entry_count: usize,
    visible_entries: usize,
) -> usize {
    let maximum = entry_count.saturating_sub(visible_entries);
    let requested = if delta_rows < 0 {
        current_offset.saturating_sub(delta_rows.unsigned_abs())
    } else {
        current_offset.saturating_add(delta_rows as usize)
    };
    requested.min(maximum)
}

/// Keep a keyboard-selected entry inside the visible browser window.
pub fn browser_offset_for_selection(
    current_offset: usize,
    selected_index: usize,
    entry_count: usize,
    visible_entries: usize,
) -> usize {
    if entry_count == 0 || visible_entries == 0 {
        return 0;
    }
    let maximum = entry_count.saturating_sub(visible_entries);
    let current = current_offset.min(maximum);
    if selected_index < current {
        selected_index.min(maximum)
    } else if selected_index >= current.saturating_add(visible_entries) {
        selected_index.saturating_add(1)
            .saturating_sub(visible_entries)
            .min(maximum)
    } else {
        current
    }
}

fn valid_key_text(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else { return false };
    text.lines().filter_map(|line| {
        let line = line.split('#').next().unwrap_or("").trim();
        let (name, value) = line.split_once('=')?;
        let value = value.trim();
        (!name.trim().is_empty()
            && matches!(value.len(), 32 | 64 | 128)
            && value.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(())
    }).count() > 0
}

/// Validate and atomically copy a console-dumped key file into app-private storage.
pub fn import_key_file(source: &Path, destination_dir: &Path, mode: BrowserMode) -> Result<PathBuf, String> {
    let name = match mode {
        BrowserMode::ProdKeys => "prod.keys",
        BrowserMode::TitleKeys => "title.keys",
        _ => return Err("KEY IMPORT MODE IS INVALID".into()),
    };
    let metadata = fs::metadata(source).map_err(|e| format!("KEY FILE STAT FAILED: {e}"))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_KEY_FILE_BYTES {
        return Err("KEY FILE MUST BE A NON-EMPTY REGULAR FILE NO LARGER THAN 1 MIB".into());
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(metadata.len() as usize)
        .map_err(|_| "KEY FILE MEMORY RESERVATION FAILED".to_owned())?;
    File::open(source).map_err(|e| format!("KEY FILE OPEN FAILED: {e}"))?
        .take(MAX_KEY_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("KEY FILE READ FAILED: {e}"))?;
    let valid = bytes.len() as u64 <= MAX_KEY_FILE_BYTES && valid_key_text(&bytes);
    bytes.fill(0);
    if !valid { return Err("KEY FILE CONTENT IS NOT A VALID HEX KEY MAP".into()); }

    fs::create_dir_all(destination_dir)
        .map_err(|e| format!("PRIVATE KEY DIRECTORY CREATE FAILED: {e}"))?;
    let destination = destination_dir.join(name);
    let temporary = destination_dir.join(format!(".{name}.importing"));
    let mut input = File::open(source).map_err(|e| format!("KEY FILE REOPEN FAILED: {e}"))?;
    let mut output = OpenOptions::new().write(true).create(true).truncate(true)
        .open(&temporary).map_err(|e| format!("KEY TEMPORARY FILE CREATE FAILED: {e}"))?;
    let copied = io::copy(&mut input, &mut output)
        .map_err(|e| format!("KEY FILE COPY FAILED: {e}"))?;
    output.sync_all().map_err(|e| format!("KEY FILE FLUSH FAILED: {e}"))?;
    drop(output);
    if copied != metadata.len() {
        let _ = fs::remove_file(&temporary);
        return Err("KEY FILE CHANGED DURING IMPORT".into());
    }
    fs::rename(&temporary, &destination).map_err(|e| {
        let _ = fs::remove_file(&temporary);
        format!("KEY FILE COMMIT FAILED: {e}")
    })?;
    Ok(destination)
}

fn registry_path(directory: &Path, base: &Path) -> PathBuf {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in base.to_string_lossy().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    directory.join(format!("{hash:016x}.links"))
}

fn encode_path(path: &Path) -> String {
    use std::fmt::Write as _;
    let mut result = String::new();
    for byte in path.to_string_lossy().as_bytes() { let _ = write!(result, "{byte:02x}"); }
    result
}

fn decode_path(value: &str) -> Option<PathBuf> {
    if value.is_empty() || value.len() % 2 != 0 { return None; }
    let bytes = value.as_bytes().chunks_exact(2).map(|pair| {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        Some(((hi << 4) | lo) as u8)
    }).collect::<Option<Vec<_>>>()?;
    Some(PathBuf::from(String::from_utf8(bytes).ok()?))
}

/// Persist a selected update/DLC path for a base package. This records a
/// selection only; callers must not treat it as mounted or authenticated.
pub fn register_content_package(
    directory: &Path, base_package: &Path, package: &Path, kind: ContentKind,
) -> Result<(), String> {
    if !is_supported_package_path(package) || !package.is_file() {
        return Err("SELECT AN EXISTING NSP OR XCI PACKAGE".into());
    }
    fs::create_dir_all(directory).map_err(|e| format!("CONTENT REGISTRY CREATE FAILED: {e}"))?;
    let path = registry_path(directory, base_package);
    let tag = match kind { ContentKind::Update => "UPDATE", ContentKind::Dlc => "DLC" };
    let entry = format!("{tag}\t{}", encode_path(package));
    let mut existing = String::new();
    if let Ok(mut file) = File::open(&path) {
        file.read_to_string(&mut existing).map_err(|e| format!("CONTENT REGISTRY READ FAILED: {e}"))?;
    }
    if existing.lines().any(|line| line == entry) { return Ok(()); }
    let mut file = OpenOptions::new().create(true).append(true).open(path)
        .map_err(|e| format!("CONTENT REGISTRY OPEN FAILED: {e}"))?;
    writeln!(file, "{entry}").map_err(|e| format!("CONTENT REGISTRY WRITE FAILED: {e}"))?;
    file.sync_all().map_err(|e| format!("CONTENT REGISTRY FLUSH FAILED: {e}"))
}

pub fn read_content_packages(directory: &Path, base_package: &Path) -> Vec<(ContentKind, PathBuf)> {
    let Ok(contents) = fs::read_to_string(registry_path(directory, base_package)) else {
        return Vec::new();
    };
    contents.lines().filter_map(|line| {
        let (kind, value) = line.split_once('\t')?;
        let kind = match kind { "UPDATE" => ContentKind::Update, "DLC" => ContentKind::Dlc, _ => return None };
        Some((kind, decode_path(value)?))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn browser_scroll_window_clamps_and_keeps_keyboard_selection_visible() {
        assert_eq!(clamp_browser_scroll_offset(0, -3, 30, 7), 0);
        assert_eq!(clamp_browser_scroll_offset(0, 4, 30, 7), 4);
        assert_eq!(clamp_browser_scroll_offset(4, 5, 30, 7), 9);
        assert_eq!(clamp_browser_scroll_offset(23, 20, 30, 7), 23);
        assert_eq!(clamp_browser_scroll_offset(23, -99, 30, 7), 0);
        assert_eq!(clamp_browser_scroll_offset(0, 10, 4, 7), 0);
        assert_eq!(browser_offset_for_selection(0, 6, 30, 7), 0);
        assert_eq!(browser_offset_for_selection(0, 7, 30, 7), 1);
        assert_eq!(browser_offset_for_selection(10, 4, 30, 7), 4);
        assert_eq!(browser_offset_for_selection(10, 12, 30, 7), 10);
        assert_eq!(browser_offset_for_selection(0, 5, 0, 7), 0);
    }

    #[test]
    fn browser_lists_more_than_the_old_1024_entry_limit() {
        let root = std::env::temp_dir().join(format!(
            "peanuts-browser-{}-{}",
            std::process::id(),
            0x5a17u32,
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..1100 {
            std::fs::create_dir(root.join(format!("folder-{index:04}"))).unwrap();
        }
        let entries = list_browser_entries(&root, BrowserMode::GameFolder).unwrap();
        assert_eq!(entries.len(), 1100);
        assert_eq!(entries[0].name, "folder-0000");
        assert_eq!(entries[1099].name, "folder-1099");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mode_filters_supported_files() {
        assert!(BrowserMode::ProdKeys.accepts_file(Path::new("prod.keys")));
        assert!(!BrowserMode::ProdKeys.accepts_file(Path::new("game.nsp")));
        assert!(BrowserMode::UpdatePackage.accepts_file(Path::new("update.NSP")));
        assert!(BrowserMode::DlcPackage.accepts_file(Path::new("dlc.xci")));
        assert!(!BrowserMode::GameFolder.accepts_file(Path::new("game.nsp")));
    }

    #[test]
    fn key_text_validation_checks_hex_key_rows() {
        assert!(valid_key_text(b"# dump\nheader_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n"));
        assert!(valid_key_text(b"rights_id = 000102030405060708090a0b0c0d0e0f\n"));
        assert!(!valid_key_text(b"not a key map\n"));
        assert!(!valid_key_text(b"header_key = 00xx\n"));
    }

    #[test]
    fn paths_round_trip_and_registries_are_per_base_title() {
        let path = PathBuf::from("/storage/emulated/0/Some Game/update.nsp");
        assert_eq!(decode_path(&encode_path(&path)), Some(path));
        assert_ne!(
            registry_path(Path::new("/content"), Path::new("/games/one.nsp")),
            registry_path(Path::new("/content"), Path::new("/games/two.nsp")),
        );
    }
}
