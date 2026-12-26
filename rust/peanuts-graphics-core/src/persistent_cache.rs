//! Bounded, crash-resistant persistent cache file I/O.
//!
//! Cache blobs are disposable accelerators: missing, truncated, oversized or
//! otherwise invalid files are cache misses. Writes stage a complete file,
//! sync it, then atomically rename it over the previous checkpoint.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Read a non-empty regular file, bounded even if its size changes after stat.
/// Missing, empty, non-regular and oversized files are cache misses.
pub fn load_bounded(path: &Path, maximum_bytes: usize) -> std::io::Result<Option<Vec<u8>>> {
    if maximum_bytes == 0 { return Ok(None); }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > maximum_bytes as u64 {
        return Ok(None);
    }
    let read_limit = u64::try_from(maximum_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut bounded = file.take(read_limit);
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(metadata.len() as usize)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::OutOfMemory, "cache allocation failed"))?;
    bounded.read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() > maximum_bytes {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn temporary_path(path: &Path) -> PathBuf {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence))
}

/// Persist a bounded cache blob without exposing partially written data.
/// A failed write/flush/sync/rename leaves the previous cache file untouched.
pub fn save_atomic(path: &Path, bytes: &[u8], maximum_bytes: usize) -> std::io::Result<()> {
    if bytes.is_empty() || maximum_bytes == 0 || bytes.len() > maximum_bytes {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid cache size"));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let temp = temporary_path(path);
    let result = (|| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

pub const fn abi_self_check() -> bool {
    core::mem::size_of::<AtomicU64>() >= core::mem::size_of::<u64>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn test_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "peanuts-persistent-cache-{}-{}",
            std::process::id(),
            TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ))
    }

    #[test]
    fn atomic_save_replaces_only_with_complete_blob() {
        let root = test_dir();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("pipeline.bin");
        fs::write(&path, b"old checkpoint").unwrap();
        save_atomic(&path, b"new complete checkpoint", 1024).unwrap();
        assert_eq!(load_bounded(&path, 1024).unwrap().unwrap(), b"new complete checkpoint");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_load_rejects_empty_and_oversized_files() {
        let root = test_dir();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("cache.bin");
        fs::write(&path, []).unwrap();
        assert!(load_bounded(&path, 4).unwrap().is_none());
        fs::write(&path, b"12345").unwrap();
        assert!(load_bounded(&path, 4).unwrap().is_none());
        assert!(save_atomic(&path, b"12345", 4).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_cache_is_a_miss() {
        let root = test_dir();
        assert!(load_bounded(&root.join("missing"), 64).unwrap().is_none());
    }

    #[test]
    fn atomic_save_rejects_invalid_inputs_without_clobbering_existing_cache() {
        let root = test_dir();
        fs::create_dir_all(&root).unwrap();
        let path = root.join("cache.bin");
        fs::write(&path, b"preserve").unwrap();
        assert!(save_atomic(&path, b"", 64).is_err());
        assert!(save_atomic(&path, b"too long", 2).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"preserve");
        fs::remove_dir_all(root).unwrap();
    }
}
