//! Read-only, priority-ordered RomFS overlays.
//!
//! The first layer has highest priority. File opens resolve to the first layer
//! containing the path. Directory listings merge same-path directories in
//! priority order; a higher-priority file shadows every lower entry.
//! File data is exposed through bounded positional reads, never whole-file
//! materialization, so large game assets do not become unbounded RAM copies.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use crate::memory_pools::{reserve_active_memory_pool, resize_active_memory_pool_lease, MemoryPoolKind, MemoryPoolLease};

use crate::romfs::{
    RomFsDirEntry, RomFsEntryType, RomFsError, RomFsFileHandle, RomFsReader,
    MAX_ROMFS_READ_BYTES,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryType {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirectoryEntry {
    pub name: String,
    pub entry_type: EntryType,
    pub file_size: u64,
    /// Retains the System-pool charge for names and their owning listing maps.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LayeredFsError {
    InvalidPath,
    NotFound,
    NotDirectory,
    NotFile,
    ReadTooLarge,
    Bktr(crate::bktr::BktrError),
    NcaRomFs(crate::nca_romfs::NcaRomFsError),
    RomFs(RomFsError),
    Io,
}

fn reserve_layered_path_scratch() -> Result<Option<MemoryPoolLease>, LayeredFsError> {
    let bytes = crate::romfs::MAX_ROMFS_PATH_BYTES
        .checked_mul(2)
        .and_then(|bytes| bytes.checked_add(4096))
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(LayeredFsError::Io)?;
    reserve_active_memory_pool(MemoryPoolKind::System, bytes)
        .map_err(|_| LayeredFsError::Io)
}

/// A stable, read-only file view. Implementations must bounds-check every read.
pub trait LayeredFileSource: Send + Sync {
    fn len(&self) -> u64;
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<usize, LayeredFsError>;
}

/// One immutable filesystem participating in an overlay.
pub trait ReadOnlyLayer: Send + Sync {
    /// Return the entry type, or None if this layer does not contain the path.
    fn entry_type(&self, normalized_path: &str) -> Result<Option<EntryType>, LayeredFsError>;
    fn open_file(
        &self,
        normalized_path: &str,
    ) -> Result<Option<Arc<dyn LayeredFileSource>>, LayeredFsError>;
    /// Return immediate children; None means the directory is absent here.
    fn read_directory(
        &self,
        normalized_path: &str,
    ) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError>;
}

/// Bounded file handle retaining the underlying layer for its full lifetime.
pub struct LayeredFileHandle {
    source: Arc<dyn LayeredFileSource>,
}

impl LayeredFileHandle {
    pub fn len(&self) -> u64 { self.source.len() }
    pub fn is_empty(&self) -> bool { self.len() == 0 }

    pub fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<usize, LayeredFsError> {
        if output.len() > MAX_ROMFS_READ_BYTES {
            return Err(LayeredFsError::ReadTooLarge);
        }
        if offset > self.len() { return Err(LayeredFsError::Io); }
        let available = self.len() - offset;
        let bounded_len = output.len().min(usize::try_from(available).unwrap_or(usize::MAX));
        self.source.read_at(offset, &mut output[..bounded_len])
    }
}

/// Maximum simultaneous LayeredFS components retained by one title namespace.
pub const MAX_READ_ONLY_LAYERS: usize = 64;

/// A read-only filesystem composed from layers in descending priority order.
pub struct LayeredFileSystem {
    layers: Vec<Arc<dyn ReadOnlyLayer>>,
    _pool_lease: Option<MemoryPoolLease>,
}

impl LayeredFileSystem {
    pub fn new(layers: Vec<Arc<dyn ReadOnlyLayer>>) -> Result<Self, LayeredFsError> {
        if layers.is_empty() { return Err(LayeredFsError::NotFound); }
        if layers.len() > MAX_READ_ONLY_LAYERS { return Err(LayeredFsError::ReadTooLarge); }
        let retained_bytes = layers.capacity()
            .checked_mul(core::mem::size_of::<Arc<dyn ReadOnlyLayer>>())
            .and_then(|bytes| bytes.checked_add(core::mem::size_of::<Self>()))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        let pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            retained_bytes.max(1),
        ).map_err(|_| LayeredFsError::Io)?;
        Ok(Self { layers, _pool_lease: pool_lease })
    }

    pub fn layer_count(&self) -> usize { self.layers.len() }

    /// The first layer containing the path determines its effective type.
    pub fn entry_type(&self, path: &str) -> Result<EntryType, LayeredFsError> {
        let _path_scratch_lease = reserve_layered_path_scratch()?;
        let path = normalize_path(path)?;
        for layer in &self.layers {
            if let Some(kind) = layer.entry_type(&path)? { return Ok(kind); }
        }
        Err(LayeredFsError::NotFound)
    }

    pub fn open_file(&self, path: &str) -> Result<LayeredFileHandle, LayeredFsError> {
        let _path_scratch_lease = reserve_layered_path_scratch()?;
        let path = normalize_path(path)?;
        for layer in &self.layers {
            match layer.entry_type(&path)? {
                Some(EntryType::Directory) => return Err(LayeredFsError::NotFile),
                Some(EntryType::File) => {
                    let source = layer.open_file(&path)?.ok_or(LayeredFsError::Io)?;
                    return Ok(LayeredFileHandle { source });
                }
                None => {}
            }
        }
        Err(LayeredFsError::NotFound)
    }

    /// Merge same-path directories. A higher-priority file shadows the path;
    /// lower-priority file conflicts are ignored beneath a higher directory.
    pub fn read_directory(&self, path: &str) -> Result<Vec<DirectoryEntry>, LayeredFsError> {
        let _path_scratch_lease = reserve_layered_path_scratch()?;
        let path = normalize_path(path)?;
        let effective = self.entry_type(&path)?;
        if effective == EntryType::File { return Err(LayeredFsError::NotDirectory); }

        let mut merged: BTreeMap<String, DirectoryEntry> = BTreeMap::new();
        let mut merge_lease: Option<MemoryPoolLease> = None;
        let mut merged_charge_bytes = 0u64;
        for layer in &self.layers {
            if layer.entry_type(&path)? != Some(EntryType::Directory) { continue; }
            let entries = layer.read_directory(&path)?.ok_or(LayeredFsError::Io)?;
            for entry in entries {
                validate_entry_name(&entry.name)?;
                if !merged.contains_key(&entry.name)
                    && merged.len() >= crate::romfs::MAX_ROMFS_TRAVERSAL_STEPS
                {
                    return Err(LayeredFsError::ReadTooLarge);
                }
                match merged.get(&entry.name) {
                    None => {
                        let entry_charge = u64::try_from(
                            entry.name.capacity()
                                .saturating_add(core::mem::size_of::<DirectoryEntry>() + 64)
                        ).map_err(|_| LayeredFsError::Io)?;
                        merged_charge_bytes = merged_charge_bytes
                            .checked_add(entry_charge)
                            .ok_or(LayeredFsError::Io)?;
                        resize_active_memory_pool_lease(
                            &mut merge_lease,
                            MemoryPoolKind::System,
                            merged_charge_bytes,
                        ).map_err(|_| LayeredFsError::Io)?;
                        merged.insert(entry.name.clone(), entry);
                    }
                    Some(existing) if existing.entry_type == EntryType::Directory
                        && entry.entry_type == EntryType::Directory => {}
                    Some(_) => {}
                }
            }
        }
        let mut output: Vec<DirectoryEntry> = merged.into_values().collect();
        let retained_bytes = output.capacity()
            .checked_mul(core::mem::size_of::<DirectoryEntry>())
            .and_then(|bytes| output.iter().try_fold(bytes, |total, entry| {
                total.checked_add(entry.name.capacity())
            }))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        resize_active_memory_pool_lease(
            &mut merge_lease,
            MemoryPoolKind::System,
            retained_bytes,
        ).map_err(|_| LayeredFsError::Io)?;
        let shared_lease = merge_lease.map(Arc::new);
        for entry in &mut output {
            entry._pool_lease = shared_lease.clone();
        }
        Ok(output)
    }
}

/// Normalize slash-separated paths and reject traversal, NUL and backslashes.
pub fn normalize_path(path: &str) -> Result<String, LayeredFsError> {
    if path.as_bytes().contains(&0) || path.contains('\\') {
        return Err(LayeredFsError::InvalidPath);
    }
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => return Err(LayeredFsError::InvalidPath),
            value => components.push(value),
        }
    }
    Ok(components.join("/"))
}

fn validate_entry_name(name: &str) -> Result<(), LayeredFsError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/')
        || name.contains('\\') || name.as_bytes().contains(&0) {
        return Err(LayeredFsError::InvalidPath);
    }
    Ok(())
}

struct RomFsLayerFile {
    reader: Arc<RomFsReader>,
    handle: RomFsFileHandle,
    _pool_lease: Option<MemoryPoolLease>,
}

impl LayeredFileSource for RomFsLayerFile {
    fn len(&self) -> u64 { self.handle.byte_len }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<usize, LayeredFsError> {
        self.reader.read_file_at(self.handle, offset, output).map_err(map_romfs_error)
    }
}

/// Adapts an IVFC-verified RomFS reader into an overlay layer.
pub struct RomFsReadOnlyLayer {
    reader: Arc<RomFsReader>,
}

impl RomFsReadOnlyLayer {
    pub fn new(reader: Arc<RomFsReader>) -> Self { Self { reader } }
}

impl ReadOnlyLayer for RomFsReadOnlyLayer {
    fn entry_type(&self, path: &str) -> Result<Option<EntryType>, LayeredFsError> {
        match self.reader.entry_type(path) {
            Ok(RomFsEntryType::File) => Ok(Some(EntryType::File)),
            Ok(RomFsEntryType::Dir) => Ok(Some(EntryType::Directory)),
            Err(RomFsError::PathNotFound) => Ok(None),
            Err(error) => Err(map_romfs_error(error)),
        }
    }

    fn open_file(&self, path: &str) -> Result<Option<Arc<dyn LayeredFileSource>>, LayeredFsError> {
        match self.reader.open_file(path) {
            Ok(handle) => {
                let pool_lease = reserve_active_memory_pool(
                    MemoryPoolKind::System,
                    (core::mem::size_of::<RomFsLayerFile>() + 96) as u64,
                ).map_err(|_| LayeredFsError::Io)?;
                Ok(Some(Arc::new(RomFsLayerFile {
                    reader: self.reader.clone(),
                    handle,
                    _pool_lease: pool_lease,
                })))
            },
            Err(RomFsError::PathNotFound) => Ok(None),
            Err(error) => Err(map_romfs_error(error)),
        }
    }

    fn read_directory(&self, path: &str) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError> {
        match self.reader.list_directory(path) {
            Ok(entries) => Ok(Some(entries.into_iter().map(convert_romfs_entry).collect())),
            Err(RomFsError::PathNotFound) => Ok(None),
            Err(error) => Err(map_romfs_error(error)),
        }
    }
}


/// Read-only directory-backed LayeredFS layer. The root is canonicalized once;
/// every resolved path must remain beneath it. File reads are bounded and
/// positional, so large mod assets are never loaded into guest RAM wholesale.
pub struct DirectoryReadOnlyLayer {
    root: PathBuf,
    _pool_lease: Option<MemoryPoolLease>,
}

impl DirectoryReadOnlyLayer {
    pub fn open(root: impl AsRef<Path>) -> Result<Self, LayeredFsError> {
        let input_path = root.as_ref();
        let requested_bytes = input_path.to_string_lossy().len()
            .checked_add(core::mem::size_of::<PathBuf>() + 64)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        let pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            requested_bytes.max(1),
        ).map_err(|_| LayeredFsError::Io)?;
        let root = fs::canonicalize(input_path).map_err(|_| LayeredFsError::Io)?;
        if !root.is_dir() { return Err(LayeredFsError::NotDirectory); }
        Ok(Self { root, _pool_lease: pool_lease })
    }

    pub fn root(&self) -> &Path { &self.root }

    fn resolve_existing(&self, path: &str) -> Result<Option<PathBuf>, LayeredFsError> {
        let normalized = normalize_path(path)?;
        let joined = if normalized.is_empty() { self.root.clone() } else { self.root.join(normalized) };
        match fs::canonicalize(&joined) {
            Ok(path) if path.starts_with(&self.root) => Ok(Some(path)),
            Ok(_) => Err(LayeredFsError::InvalidPath),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(LayeredFsError::Io),
        }
    }
}

struct DirectoryLayerFile { file: Mutex<File>, len: u64 }

impl LayeredFileSource for DirectoryLayerFile {
    fn len(&self) -> u64 { self.len }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<usize, LayeredFsError> {
        if output.len() > MAX_ROMFS_READ_BYTES { return Err(LayeredFsError::ReadTooLarge); }
        if offset > self.len { return Err(LayeredFsError::Io); }
        if output.is_empty() || offset == self.len { return Ok(0); }
        let count = output.len().min(usize::try_from(self.len - offset).unwrap_or(usize::MAX));
        let mut file = self.file.lock().map_err(|_| LayeredFsError::Io)?;
        file.seek(SeekFrom::Start(offset)).map_err(|_| LayeredFsError::Io)?;
        file.read(&mut output[..count]).map_err(|_| LayeredFsError::Io)
    }
}

impl ReadOnlyLayer for DirectoryReadOnlyLayer {
    fn entry_type(&self, path: &str) -> Result<Option<EntryType>, LayeredFsError> {
        let Some(path) = self.resolve_existing(path)? else { return Ok(None); };
        let metadata = fs::metadata(path).map_err(|_| LayeredFsError::Io)?;
        Ok(if metadata.is_file() { Some(EntryType::File) }
           else if metadata.is_dir() { Some(EntryType::Directory) } else { None })
    }

    fn open_file(&self, path: &str) -> Result<Option<Arc<dyn LayeredFileSource>>, LayeredFsError> {
        let Some(path) = self.resolve_existing(path)? else { return Ok(None); };
        let metadata = fs::metadata(&path).map_err(|_| LayeredFsError::Io)?;
        if !metadata.is_file() { return Err(LayeredFsError::NotFile); }
        let file = File::open(path).map_err(|_| LayeredFsError::Io)?;
        Ok(Some(Arc::new(DirectoryLayerFile { file: Mutex::new(file), len: metadata.len() })))
    }

    fn read_directory(&self, path: &str) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError> {
        let Some(path) = self.resolve_existing(path)? else { return Ok(None); };
        if !fs::metadata(&path).map_err(|_| LayeredFsError::Io)?.is_dir() {
            return Err(LayeredFsError::NotDirectory);
        }
        // The directory has no cheap count query, so reserve the parser's
        // bounded child/name envelope before the first Rust-owned allocation.
        let maximum_bytes = crate::romfs::MAX_ROMFS_TRAVERSAL_STEPS
            .checked_mul(core::mem::size_of::<DirectoryEntry>() + crate::romfs::MAX_ROMFS_PATH_BYTES)
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, maximum_bytes)
            .map_err(|_| LayeredFsError::Io)?;
        let mut output = Vec::new();
        output.try_reserve_exact(crate::romfs::MAX_ROMFS_TRAVERSAL_STEPS)
            .map_err(|_| LayeredFsError::Io)?;
        for item in fs::read_dir(path).map_err(|_| LayeredFsError::Io)? {
            let item = item.map_err(|_| LayeredFsError::Io)?;
            let kind = item.file_type().map_err(|_| LayeredFsError::Io)?;
            if kind.is_symlink() || (!kind.is_file() && !kind.is_dir()) { continue; }
            let Some(name) = item.file_name().to_str().map(str::to_owned) else { continue; };
            if output.len() >= crate::romfs::MAX_ROMFS_TRAVERSAL_STEPS {
                return Err(LayeredFsError::ReadTooLarge);
            }
            validate_entry_name(&name)?;
            let file_size = if kind.is_file() {
                item.metadata().map_err(|_| LayeredFsError::Io)?.len()
            } else { 0 };
            output.push(DirectoryEntry {
                name,
                entry_type: if kind.is_file() { EntryType::File } else { EntryType::Directory },
                file_size,
                _pool_lease: None,
            });
        }
        output.sort_by(|a, b| a.name.cmp(&b.name));
        let retained_bytes = output.capacity()
            .checked_mul(core::mem::size_of::<DirectoryEntry>())
            .and_then(|bytes| output.iter().try_fold(bytes, |total, entry| {
                total.checked_add(entry.name.capacity())
            }))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        if retained_bytes == 0 {
            pool_lease.take();
        } else if let Some(lease) = pool_lease.as_mut() {
            lease.resize(retained_bytes).map_err(|_| LayeredFsError::Io)?;
        }
        let lease = pool_lease.map(Arc::new);
        for entry in &mut output { entry._pool_lease = lease.clone(); }
        Ok(Some(output))
    }
}

fn convert_romfs_entry(entry: RomFsDirEntry) -> DirectoryEntry {
    DirectoryEntry {
        name: entry.name,
        entry_type: match entry.entry_type {
            RomFsEntryType::File => EntryType::File,
            RomFsEntryType::Dir => EntryType::Directory,
        },
        file_size: entry.file_size,
        _pool_lease: entry._pool_lease,
    }
}

fn map_romfs_error(error: RomFsError) -> LayeredFsError {
    match error {
        RomFsError::InvalidPath => LayeredFsError::InvalidPath,
        RomFsError::PathNotFound => LayeredFsError::NotFound,
        RomFsError::NotAFile => LayeredFsError::NotFile,
        RomFsError::NotADirectory => LayeredFsError::NotDirectory,
        RomFsError::ReadTooLarge => LayeredFsError::ReadTooLarge,
        _ => LayeredFsError::Io,
    }
}

pub const fn abi_self_check() -> bool {
    MAX_ROMFS_READ_BYTES == 1024 * 1024
        && core::mem::size_of::<EntryType>() == 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct MemoryFile(Arc<Vec<u8>>);
    impl LayeredFileSource for MemoryFile {
        fn len(&self) -> u64 { self.0.len() as u64 }
        fn read_at(&self, offset: u64, out: &mut [u8]) -> Result<usize, LayeredFsError> {
            let start = usize::try_from(offset).map_err(|_| LayeredFsError::Io)?;
            let end = start.checked_add(out.len()).ok_or(LayeredFsError::Io)?;
            let src = self.0.get(start..end).ok_or(LayeredFsError::Io)?;
            out.copy_from_slice(src);
            Ok(out.len())
        }
    }

    #[derive(Default)]
    struct MemoryLayer {
        files: BTreeMap<String, Arc<Vec<u8>>>,
        dirs: BTreeMap<String, Vec<DirectoryEntry>>,
    }

    impl ReadOnlyLayer for MemoryLayer {
        fn entry_type(&self, path: &str) -> Result<Option<EntryType>, LayeredFsError> {
            Ok(if self.files.contains_key(path) { Some(EntryType::File) }
            else if self.dirs.contains_key(path) { Some(EntryType::Directory) } else { None })
        }
        fn open_file(&self, path: &str) -> Result<Option<Arc<dyn LayeredFileSource>>, LayeredFsError> {
            Ok(self.files.get(path).cloned().map(|v| Arc::new(MemoryFile(v)) as Arc<dyn LayeredFileSource>))
        }
        fn read_directory(&self, path: &str) -> Result<Option<Vec<DirectoryEntry>>, LayeredFsError> {
            Ok(self.dirs.get(path).cloned())
        }
    }

    fn layer(files: &[(&str, &[u8])], dirs: &[(&str, &[(&str, EntryType)])]) -> Arc<dyn ReadOnlyLayer> {
        let mut result = MemoryLayer::default();
        for (path, bytes) in files { result.files.insert((*path).into(), Arc::new(bytes.to_vec())); }
        for (path, entries) in dirs {
            result.dirs.insert((*path).into(), entries.iter().map(|(name, kind)| DirectoryEntry {
                name: (*name).into(), entry_type: *kind, file_size: 0, _pool_lease: None,
            }).collect());
        }
        Arc::new(result)
    }


    #[test]
    fn directory_layer_reads_files_and_rejects_parent_traversal() {
        use std::fs;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "peanuts-layeredfs-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("romfs/sub")).unwrap();
        fs::write(root.join("romfs/sub/data.bin"), b"mod-data").unwrap();
        let directory_layer = Arc::new(DirectoryReadOnlyLayer::open(&root).unwrap());
        let base = layer(&[("romfs/sub/data.bin", b"base-data")], &[]);
        let filesystem = LayeredFileSystem::new(vec![directory_layer.clone(), base]).unwrap();
        let file = filesystem.open_file("romfs/sub/data.bin").unwrap();
        let mut bytes = [0u8; 8];
        assert_eq!(file.read_at(0, &mut bytes).unwrap(), 8);
        assert_eq!(&bytes, b"mod-data");
        assert_eq!(directory_layer.entry_type("../escape"), Err(LayeredFsError::InvalidPath));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn higher_priority_file_shadows_lower_file_and_directory() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[("romfs/a", b"mod")], &[]),
            layer(&[("romfs/a", b"base")], &[("romfs/a", &[])]),
        ]).unwrap();
        let handle = fs.open_file("romfs/a").unwrap();
        let mut bytes = [0; 3];
        assert_eq!(handle.read_at(0, &mut bytes).unwrap(), 3);
        assert_eq!(&bytes, b"mod");
        assert_eq!(fs.read_directory("romfs/a"), Err(LayeredFsError::NotDirectory));
    }

    #[test]
    fn missing_file_falls_through_to_base_layer() {
        let fs = LayeredFileSystem::new(vec![layer(&[], &[]), layer(&[("romfs/a", b"base")], &[])]).unwrap();
        let handle = fs.open_file("romfs/a").unwrap();
        let mut bytes = [0; 4];
        handle.read_at(0, &mut bytes).unwrap();
        assert_eq!(&bytes, b"base");
    }

    #[test]
    fn directory_listing_merges_and_keeps_high_priority_conflict() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[], &[("romfs", &[("same", EntryType::File), ("mod", EntryType::Directory)])]),
            layer(&[], &[("romfs", &[("same", EntryType::Directory), ("base", EntryType::File)])]),
        ]).unwrap();
        assert_eq!(fs.read_directory("romfs").unwrap().iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["base", "mod", "same"]);
        assert_eq!(fs.read_directory("romfs").unwrap().iter().find(|e| e.name == "same").unwrap().entry_type, EntryType::File);
    }

    #[test]
    fn lower_priority_file_conflict_does_not_hide_lower_directory_entries() {
        let fs = LayeredFileSystem::new(vec![
            layer(&[], &[("romfs", &[("keep", EntryType::Directory)])]),
            layer(&[("romfs", b"conflict")], &[]),
            layer(&[], &[("romfs", &[("lower", EntryType::File)])]),
        ]).unwrap();
        let names = fs.read_directory("romfs").unwrap().into_iter().map(|e| e.name).collect::<Vec<_>>();
        assert_eq!(names, vec!["keep", "lower"]);
    }

    #[test]
    fn path_traversal_and_backslashes_are_rejected() {
        assert_eq!(normalize_path("../escape"), Err(LayeredFsError::InvalidPath));
        assert_eq!(normalize_path("romfs\\..\\escape"), Err(LayeredFsError::InvalidPath));
        assert_eq!(normalize_path("romfs/./file"), Ok("romfs/file".into()));
    }

    #[test]
    fn bounded_reads_reject_oversized_requests() {
        let fs = LayeredFileSystem::new(vec![layer(&[("large", b"data")], &[])]).unwrap();
        let file = fs.open_file("large").unwrap();
        let mut output = vec![0; MAX_ROMFS_READ_BYTES + 1];
        assert_eq!(file.read_at(0, &mut output), Err(LayeredFsError::ReadTooLarge));
    }

    #[test]
    fn missing_paths_fail_closed() {
        let fs = LayeredFileSystem::new(vec![layer(&[], &[])]).unwrap();
        assert_eq!(fs.open_file("missing").err(), Some(LayeredFsError::NotFound));
        assert_eq!(fs.read_directory("missing"), Err(LayeredFsError::NotFound));
    }

    #[test]
    fn empty_layer_list_is_rejected() {
        assert!(matches!(LayeredFileSystem::new(Vec::new()), Err(LayeredFsError::NotFound)));
    }
}
