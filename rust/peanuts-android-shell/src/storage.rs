//! Rust-native filesystem browser and private key/content registry.

use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const MAX_BROWSER_ENTRIES: usize = 8192;
pub const MAX_KEY_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_CONTENT_PACKAGES_PER_KIND: usize = 32;
pub const MAX_CONTENT_REGISTRY_BYTES: u64 = 256 * 1024;
pub const MAX_GAME_SCAN_DEPTH: usize = 12;
pub const MAX_GAME_SCAN_DIRECTORIES: usize = 8192;
pub const MAX_GAME_SCAN_PACKAGES: usize = 4096;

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
            Self::ProdKeys | Self::TitleKeys => {
                let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
                let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
                extension.eq_ignore_ascii_case("keys")
                    || extension.eq_ignore_ascii_case("txt")
                    || file_name.eq_ignore_ascii_case("prod")
                    || file_name.eq_ignore_ascii_case("title")
            },
            Self::UpdatePackage | Self::DlcPackage => is_supported_package_path(path),
        }
    }
}

pub fn is_supported_package_path(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("nsp") || ext.eq_ignore_ascii_case("xci")
    })
}


#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredGamePackage {
    /// Path relative to the selected game folder; keeps nested names distinct.
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GamePackageScan {
    pub packages: Vec<DiscoveredGamePackage>,
    pub unreadable_directories: usize,
    pub truncated: bool,
}

/// Recursively discover NSP/XCI packages below the user-selected game folder.
///
/// The scan is bounded by depth, directory count and package count. Symlinks
/// are never followed. Per-child permission errors are counted so the launcher
/// can distinguish an empty folder from a folder tree it could not read.
pub fn discover_game_packages(root: &Path) -> io::Result<GamePackageScan> {
    let root_metadata = fs::metadata(root)?;
    if !root_metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "selected game folder is not a directory",
        ));
    }

    let mut pending = VecDeque::new();
    pending.try_reserve(1).map_err(|_| {
        io::Error::new(io::ErrorKind::OutOfMemory, "game scan queue allocation failed")
    })?;
    pending.push_back((root.to_path_buf(), 0usize));

    let mut packages = Vec::new();
    let mut visited_directories = 0usize;
    let mut unreadable_directories = 0usize;
    let mut truncated = false;

    while let Some((directory, depth)) = pending.pop_front() {
        if visited_directories >= MAX_GAME_SCAN_DIRECTORIES {
            truncated = true;
            break;
        }
        visited_directories += 1;

        let read_dir = match fs::read_dir(&directory) {
            Ok(read_dir) => read_dir,
            Err(error) if directory == root => return Err(error),
            Err(_) => {
                unreadable_directories = unreadable_directories.saturating_add(1);
                continue;
            }
        };

        for item in read_dir {
            let item = match item {
                Ok(item) => item,
                Err(_) => {
                    unreadable_directories = unreadable_directories.saturating_add(1);
                    continue;
                }
            };
            let file_type = match item.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    unreadable_directories = unreadable_directories.saturating_add(1);
                    continue;
                }
            };
            if file_type.is_symlink() {
                continue;
            }

            let path = item.path();
            if file_type.is_dir() {
                if depth >= MAX_GAME_SCAN_DEPTH {
                    truncated = true;
                    continue;
                }
                if pending.len() >= MAX_GAME_SCAN_DIRECTORIES {
                    truncated = true;
                    continue;
                }
                pending.try_reserve(1).map_err(|_| {
                    io::Error::new(io::ErrorKind::OutOfMemory, "game scan queue allocation failed")
                })?;
                pending.push_back((path, depth + 1));
                continue;
            }
            if !file_type.is_file() || !is_supported_package_path(&path) {
                continue;
            }
            if packages.len() >= MAX_GAME_SCAN_PACKAGES {
                truncated = true;
                break;
            }
            packages.try_reserve(1).map_err(|_| {
                io::Error::new(io::ErrorKind::OutOfMemory, "game package list allocation failed")
            })?;
            let name = path.strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            packages.push(DiscoveredGamePackage { name, path });
        }
        if truncated && packages.len() >= MAX_GAME_SCAN_PACKAGES {
            break;
        }
    }

    packages.sort_by(|left, right| {
        left.name.to_ascii_lowercase().cmp(&right.name.to_ascii_lowercase())
    });
    Ok(GamePackageScan {
        packages,
        unreadable_directories,
        truncated,
    })
}

pub fn shared_storage_root() -> PathBuf {
    PathBuf::from("/storage/emulated/0")
}

/// Probe only whether the shared-storage root can be enumerated. This does
/// not prove MANAGE_EXTERNAL_STORAGE has been granted or that every child
/// directory is readable; those permissions must be tested per folder.
pub fn shared_storage_root_is_accessible() -> bool {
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

/// Persist a selected update/DLC path for one base package.
///
/// This stores user selection only. The authenticated title loader verifies the
/// package CNMT, package catalog, NCA hashes and title relationship at launch.
pub fn register_content_package(
    directory: &Path,
    base_package: &Path,
    package: &Path,
    kind: ContentKind,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(package)
        .map_err(|error| format!("CONTENT PACKAGE STAT FAILED: {error}"))?;
    if !metadata.file_type().is_file() || !is_supported_package_path(package) {
        return Err("SELECT AN EXISTING REGULAR NSP OR XCI PACKAGE".into());
    }
    fs::create_dir_all(directory)
        .map_err(|error| format!("CONTENT REGISTRY CREATE FAILED: {error}"))?;
    let path = registry_path(directory, base_package);
    let tag = match kind {
        ContentKind::Update => "UPDATE",
        ContentKind::Dlc => "DLC",
    };
    let entry = format!("{tag}\t{}", encode_path(package));
    let existing = read_registry_text(&path)?;
    if existing.lines().any(|line| line == entry) {
        return Ok(());
    }
    let current = parse_content_registry(&existing);
    let count = current.iter().filter(|(existing_kind, _)| *existing_kind == kind).count();
    if count >= MAX_CONTENT_PACKAGES_PER_KIND {
        return Err(format!(
            "AT MOST {MAX_CONTENT_PACKAGES_PER_KIND} {} PACKAGES CAN BE REGISTERED",
            if kind == ContentKind::Update { "UPDATE" } else { "DLC" },
        ));
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("CONTENT REGISTRY OPEN FAILED: {error}"))?;
    writeln!(file, "{entry}")
        .map_err(|error| format!("CONTENT REGISTRY WRITE FAILED: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("CONTENT REGISTRY FLUSH FAILED: {error}"))
}

fn read_registry_text(path: &Path) -> Result<String, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(format!("CONTENT REGISTRY STAT FAILED: {error}")),
    };
    if !metadata.is_file() || metadata.len() > MAX_CONTENT_REGISTRY_BYTES {
        return Err("CONTENT REGISTRY IS NOT A BOUNDED REGULAR FILE".into());
    }
    let mut contents = String::new();
    File::open(path)
        .map_err(|error| format!("CONTENT REGISTRY OPEN FAILED: {error}"))?
        .take(MAX_CONTENT_REGISTRY_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|error| format!("CONTENT REGISTRY READ FAILED: {error}"))?;
    if contents.len() as u64 > MAX_CONTENT_REGISTRY_BYTES {
        return Err("CONTENT REGISTRY EXCEEDS ITS SIZE LIMIT".into());
    }
    Ok(contents)
}

fn parse_content_registry(contents: &str) -> Vec<(ContentKind, PathBuf)> {
    let mut output: Vec<(ContentKind, PathBuf)> = Vec::new();
    for line in contents.lines().take(MAX_CONTENT_PACKAGES_PER_KIND * 2) {
        let Some((kind, value)) = line.split_once('\t') else {
            continue;
        };
        let kind = match kind {
            "UPDATE" => ContentKind::Update,
            "DLC" => ContentKind::Dlc,
            _ => continue,
        };
        let Some(path) = decode_path(value) else {
            continue;
        };
        if !is_supported_package_path(&path) {
            continue;
        }
        if output.iter().filter(|(existing_kind, _)| *existing_kind == kind).count()
            >= MAX_CONTENT_PACKAGES_PER_KIND
        {
            continue;
        }
        output.push((kind, path));
    }
    output
}

/// Remove a previously registered package without touching the package file.
pub fn unregister_content_package(
    directory: &Path,
    base_package: &Path,
    package: &Path,
    kind: ContentKind,
) -> Result<(), String> {
    let registry = registry_path(directory, base_package);
    let contents = read_registry_text(&registry)?;
    let existing = parse_content_registry(&contents);
    let mut retained = Vec::new();
    retained.try_reserve_exact(existing.len())
        .map_err(|_| "CONTENT REGISTRY MEMORY RESERVATION FAILED".to_owned())?;
    let mut removed = false;
    for (existing_kind, existing_path) in existing {
        if existing_kind == kind && existing_path == package && !removed {
            removed = true;
        } else {
            retained.push((existing_kind, existing_path));
        }
    }
    if !removed {
        return Err("SELECTED CONTENT PACKAGE WAS NOT REGISTERED".into());
    }
    let mut replacement = String::new();
    for (existing_kind, existing_path) in retained {
        let tag = match existing_kind {
            ContentKind::Update => "UPDATE",
            ContentKind::Dlc => "DLC",
        };
        use std::fmt::Write as _;
        writeln!(&mut replacement, "{tag}\t{}", encode_path(&existing_path))
            .map_err(|_| "CONTENT REGISTRY ENCODING FAILED".to_owned())?;
    }
    let temporary = registry.with_extension("links.replacing");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&temporary)
        .map_err(|error| format!("CONTENT REGISTRY TEMPORARY FILE CREATE FAILED: {error}"))?;
    file.write_all(replacement.as_bytes())
        .map_err(|error| format!("CONTENT REGISTRY TEMPORARY FILE WRITE FAILED: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("CONTENT REGISTRY TEMPORARY FILE FLUSH FAILED: {error}"))?;
    drop(file);
    fs::rename(&temporary, &registry).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("CONTENT REGISTRY REPLACE FAILED: {error}")
    })
}

pub fn read_content_packages(
    directory: &Path,
    base_package: &Path,
) -> Vec<(ContentKind, PathBuf)> {
    let registry = registry_path(directory, base_package);
    let Ok(contents) = read_registry_text(&registry) else {
        return Vec::new();
    };
    parse_content_registry(&contents)
        .into_iter()
        .filter(|(_, path)| {
            fs::symlink_metadata(path)
                .is_ok_and(|metadata| metadata.file_type().is_file())
        })
        .collect()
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
    fn content_registry_registers_deduplicates_and_removes_selected_packages() {
        let root = std::env::temp_dir().join(format!(
            "peanuts-content-registry-{}-{}",
            std::process::id(),
            0x2b91u32,
        ));
        let _ = fs::remove_dir_all(&root);
        let registry_dir = root.join("registry");
        let game_dir = root.join("games");
        fs::create_dir_all(&registry_dir).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        let base = game_dir.join("base.nsp");
        let update = game_dir.join("update.nsp");
        let dlc = game_dir.join("dlc.xci");
        fs::write(&base, b"base").unwrap();
        fs::write(&update, b"update").unwrap();
        fs::write(&dlc, b"dlc").unwrap();
        register_content_package(&registry_dir, &base, &update, ContentKind::Update).unwrap();
        register_content_package(&registry_dir, &base, &update, ContentKind::Update).unwrap();
        register_content_package(&registry_dir, &base, &dlc, ContentKind::Dlc).unwrap();
        assert_eq!(read_content_packages(&registry_dir, &base).len(), 2);
        unregister_content_package(&registry_dir, &base, &update, ContentKind::Update).unwrap();
        assert_eq!(
            read_content_packages(&registry_dir, &base),
            vec![(ContentKind::Dlc, dlc.clone())],
        );
        assert!(unregister_content_package(
            &registry_dir, &base, &update, ContentKind::Update,
        ).is_err());
        assert!(dlc.is_file());
        assert!(base.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn content_registry_rejects_symlinked_package_entries() {
        let root = std::env::temp_dir().join(format!(
            "peanuts-content-symlink-{}-{}",
            std::process::id(),
            0x5c73u32,
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let target = root.join("target.nsp");
        let link = root.join("linked.nsp");
        let base = root.join("base.nsp");
        fs::write(&target, b"target").unwrap();
        fs::write(&base, b"base").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(register_content_package(&root, &base, &link, ContentKind::Dlc).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn game_discovery_finds_nested_nsp_and_xci_packages_and_keeps_relative_paths() {
        let root = std::env::temp_dir().join(format!(
            "peanuts-game-scan-{}-{}",
            std::process::id(),
            0x7a31u32,
        ));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("Games").join("Adventure");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("top-level.nsp"), b"nsp").unwrap();
        fs::write(nested.join("update.XCI"), b"xci").unwrap();
        fs::write(nested.join("ignore.nca"), b"nca").unwrap();
        fs::write(root.join("not-a-package.nsp.bak"), b"bak").unwrap();

        let scan = discover_game_packages(&root).unwrap();
        assert_eq!(scan.packages.len(), 2);
        assert!(scan.packages.iter().any(|entry| entry.name == "top-level.nsp"));
        assert!(scan.packages.iter().any(|entry| {
            entry.name == "Games/Adventure/update.XCI"
        }));
        assert_eq!(scan.unreadable_directories, 0);
        assert!(!scan.truncated);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn key_browser_accepts_common_export_names_but_validates_contents_on_import() {
        assert!(BrowserMode::ProdKeys.accepts_file(Path::new("prod.keys")));
        assert!(BrowserMode::ProdKeys.accepts_file(Path::new("prod.keys.txt")));
        assert!(BrowserMode::TitleKeys.accepts_file(Path::new("title.keys.txt")));
        assert!(BrowserMode::TitleKeys.accepts_file(Path::new("title")));
        assert!(!BrowserMode::ProdKeys.accepts_file(Path::new("game.nsp")));
        assert!(!BrowserMode::TitleKeys.accepts_file(Path::new("screenshot.png")));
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
