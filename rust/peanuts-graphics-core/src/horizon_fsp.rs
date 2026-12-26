//! Horizon `fsp-srv` / `IStorage` / `IFileSystem` / `IFile` service state.
//!
//! Command IDs and request/response layouts are verified directly against
//! public ISC-licensed `switchbrew/libnx/nx/source/services/fs.c` and `fs.h`:
//! - `fsp-srv`: `1` `SetCurrentProcess`, `200` `OpenDataStorageByCurrentProcess`, `202` `OpenDataStorageByDataId(storage_id, data_id)`.
//! - `IStorage`: `0` `Read(s64 offset, u64 size)`, `4` `GetSize(out s64)`.
//! - `IFileSystem`: `7` `GetEntryType`, `8` `OpenFile`, `9` `OpenDirectory`.
//! - `IFile`: `0` `Read`, `1` `Write`, `2` `Flush`, `4` `GetSize`.
//! - `IDirectory`: `0` `Read`, `1` `GetEntryCount`.
//!
//! Read-only RomFS enforces `MAX_ROMFS_READ_BYTES` (1 MiB) per call and never
//! fakes success for unmounted save/SD storage.

use crate::romfs::{RomFsEntryType, RomFsError, RomFsFileHandle, RomFsReader, RomFsSource, MAX_ROMFS_READ_BYTES};
use crate::layered_fs::{LayeredFileHandle, LayeredFsError};
use crate::mounted_title_fs::MountedTitleFileSystem;
use std::sync::Arc;

/// Official Switch Horizon `MAKERESULT(mod, desc) = (mod & 0x1ff) | ((desc & 0x1fff) << 9)`.
pub const fn horizon_result(module: u32, description: u32) -> u64 {
    ((module & 0x1ff) | ((description & 0x1fff) << 9)) as u64
}

pub const FS_MODULE: u32 = 2;
pub const RESULT_FS_PATH_NOT_FOUND: u64 = horizon_result(FS_MODULE, 1);
pub const RESULT_FS_TARGET_NOT_FOUND: u64 = horizon_result(FS_MODULE, 1002);
pub const RESULT_FS_UNSUPPORTED_OPERATION: u64 = horizon_result(FS_MODULE, 6301);
pub const RESULT_FS_OUT_OF_RANGE: u64 = horizon_result(FS_MODULE, 6002);

// Verified libnx `fs.c` command IDs.
pub const FSP_CMD_SET_CURRENT_PROCESS: u32 = 1;
pub const FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS: u32 = 200;
pub const FSP_CMD_OPEN_DATA_STORAGE_BY_DATA_ID: u32 = 202;

pub const ISTORAGE_CMD_READ: u32 = 0;
pub const ISTORAGE_CMD_GET_SIZE: u32 = 4;

pub const IFS_CMD_GET_ENTRY_TYPE: u32 = 7;
pub const IFS_CMD_OPEN_FILE: u32 = 8;
pub const IFS_CMD_OPEN_DIRECTORY: u32 = 9;

pub const IFILE_CMD_READ: u32 = 0;
pub const IFILE_CMD_WRITE: u32 = 1;
pub const IFILE_CMD_FLUSH: u32 = 2;
pub const IFILE_CMD_GET_SIZE: u32 = 4;

pub const IDIR_CMD_READ: u32 = 0;
pub const IDIR_CMD_GET_ENTRY_COUNT: u32 = 1;

enum MountedFileSystem {
    RomFs(RomFsReader),
    Composed(MountedTitleFileSystem),
}

enum OpenFileHandle {
    RomFs(RomFsFileHandle),
    Layered(LayeredFileHandle),
    Dlc(LayeredFileHandle),
}

pub struct FspServiceState {
    pub process_initialized: bool,
    romfs: Option<MountedFileSystem>,
    open_files: Vec<Option<OpenFileHandle>>,
}

impl Default for FspServiceState {
    fn default() -> Self {
        Self::new()
    }
}

impl FspServiceState {
    pub fn new() -> Self {
        Self {
            process_initialized: false,
            romfs: None,
            open_files: (0..16).map(|_| None).collect(),
        }
    }

    pub fn attach_romfs(&mut self, source: Arc<dyn RomFsSource>) -> Result<(), RomFsError> {
        self.romfs = Some(MountedFileSystem::RomFs(RomFsReader::open(source)?));
        Ok(())
    }

    /// Attach a composed read-only title filesystem. Guest IFile opens then
    /// resolve through mod > BKTR update > base precedence. The legacy raw
    /// IStorage view remains the base RomFS image because an overlay has no
    /// single contiguous serialized representation.
    pub fn attach_mounted_title_filesystem(
        &mut self,
        filesystem: MountedTitleFileSystem,
    ) {
        self.romfs = Some(MountedFileSystem::Composed(filesystem));
        self.open_files.fill_with(|| None);
    }

    /// Attach one authenticated DLC RomFS to the existing composed title.
    /// AOC index identity is supplied by the CNMT-derived caller and remains
    /// outside the base game's root namespace.
    pub fn attach_verified_dlc_reader(
        &mut self,
        base_title_id: u64,
        dlc_index: u32,
        reader: Arc<RomFsReader>,
    ) -> Result<(), u64> {
        let base_only_reader = match self.romfs.as_ref() {
            Some(MountedFileSystem::RomFs(base_reader)) => Some(base_reader.clone()),
            Some(MountedFileSystem::Composed(_)) => None,
            None => return Err(RESULT_FS_TARGET_NOT_FOUND),
        };
        if let Some(base_reader) = base_only_reader {
            // A base-only title is promoted to the same composed mount used by
            // update titles. Existing base reads remain equivalent; DLC stays
            // in its separate indexed namespace.
            let mounted = MountedTitleFileSystem::new(
                base_title_id,
                Arc::new(base_reader),
                None,
                Vec::new(),
                vec![(dlc_index, reader)],
            ).map_err(map_layered_error)?;
            self.romfs = Some(MountedFileSystem::Composed(mounted));
            self.open_files.fill_with(|| None);
            return Ok(());
        }

        let Some(MountedFileSystem::Composed(mounted)) = self.romfs.as_mut() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        mounted.attach_verified_dlc_reader(dlc_index, reader)
            .map_err(map_layered_error)
    }

    /// Attach a staged LayeredFS directory to the exact title. A base-only
    /// mount is promoted to a composed mount before the mod becomes visible.
    pub fn attach_layeredfs_mod(
        &mut self,
        base_title_id: u64,
        layer: Arc<dyn crate::layered_fs::ReadOnlyLayer>,
    ) -> Result<(), u64> {
        let base_only_reader = match self.romfs.as_ref() {
            Some(MountedFileSystem::RomFs(reader)) => Some(reader.clone()),
            Some(MountedFileSystem::Composed(_)) => None,
            None => return Err(RESULT_FS_TARGET_NOT_FOUND),
        };
        if let Some(base_reader) = base_only_reader {
            let mut mounted = MountedTitleFileSystem::new(
                base_title_id, Arc::new(base_reader), None, Vec::new(), Vec::new(),
            ).map_err(map_layered_error)?;
            mounted.attach_mod_layer(layer).map_err(map_layered_error)?;
            self.romfs = Some(MountedFileSystem::Composed(mounted));
            self.open_files.fill_with(|| None);
            return Ok(());
        }
        let Some(MountedFileSystem::Composed(mounted)) = self.romfs.as_mut() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        if mounted.base_title_id() != base_title_id { return Err(RESULT_FS_TARGET_NOT_FOUND); }
        mounted.attach_mod_layer(layer).map_err(map_layered_error)?;
        self.open_files.fill_with(|| None);
        Ok(())
    }

    pub fn has_romfs(&self) -> bool {
        self.romfs.is_some()
    }

    pub fn romfs_storage_size(&self) -> Option<u64> {
        self.romfs.as_ref().map(|filesystem| match filesystem {
            MountedFileSystem::RomFs(reader) => reader.total_len(),
            MountedFileSystem::Composed(mounted) => mounted.base_reader().total_len(),
        })
    }

    fn dlc_storage_reader(&self, data_id: u64) -> Option<&Arc<RomFsReader>> {
        match self.romfs.as_ref()? {
            MountedFileSystem::Composed(mounted) => mounted.dlc_reader_by_title_id(data_id),
            MountedFileSystem::RomFs(_) => None,
        }
    }

    /// Whether an already-authenticated DLC RomFS can satisfy FSP command 202.
    /// Imported packages are virtualized independent of their original storage
    /// location, but invalid NcmStorageId values and foreign title IDs fail closed.
    pub fn can_open_data_storage_by_data_id(&self, storage_id: u8, data_id: u64) -> bool {
        (1..=6).contains(&storage_id) && self.dlc_storage_reader(data_id).is_some()
    }

    pub fn data_storage_size(&self, data_id: Option<u64>) -> Option<u64> {
        match data_id {
            None => self.romfs_storage_size(),
            Some(id) => self.dlc_storage_reader(id).map(|reader| reader.total_len()),
        }
    }

    pub fn read_data_storage(
        &self,
        data_id: Option<u64>,
        offset: i64,
        out: &mut [u8],
    ) -> Result<(), u64> {
        let Some(data_id) = data_id else {
            return self.read_romfs_storage(offset, out);
        };
        if offset < 0 || out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RESULT_FS_OUT_OF_RANGE);
        }
        let reader = self.dlc_storage_reader(data_id)
            .ok_or(RESULT_FS_TARGET_NOT_FOUND)?;
        reader.read_storage_at(offset as u64, out)
            .map_err(|_| RESULT_FS_OUT_OF_RANGE)
    }

    pub fn read_romfs_storage(&self, offset: i64, out: &mut [u8]) -> Result<(), u64> {
        let Some(romfs) = self.romfs.as_ref() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        if offset < 0 || out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RESULT_FS_OUT_OF_RANGE);
        }
        let reader = match romfs {
            MountedFileSystem::RomFs(reader) => reader,
            MountedFileSystem::Composed(mounted) => mounted.base_reader().as_ref(),
        };
        reader.read_storage_at(offset as u64, out)
            .map_err(|_| RESULT_FS_OUT_OF_RANGE)
    }

    pub fn entry_type(&self, path: &str) -> Result<RomFsEntryType, u64> {
        let Some(romfs) = self.romfs.as_ref() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        match romfs {
            MountedFileSystem::RomFs(reader) => reader.entry_type(path).map_err(map_romfs_error),
            MountedFileSystem::Composed(mounted) => mounted.entry_type(path).map_err(map_layered_error),
        }
    }

    pub fn open_file(&mut self, path: &str) -> Result<usize, u64> {
        let Some(romfs) = self.romfs.as_ref() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        let handle = match romfs {
            MountedFileSystem::RomFs(reader) => {
                OpenFileHandle::RomFs(reader.open_file(path).map_err(map_romfs_error)?)
            }
            MountedFileSystem::Composed(mounted) => {
                OpenFileHandle::Layered(mounted.open_file(path).map_err(map_layered_error)?)
            }
        };
        let Some((idx, slot)) = self.open_files.iter_mut().enumerate().find(|(_, s)| s.is_none()) else {
            return Err(RESULT_FS_UNSUPPORTED_OPERATION);
        };
        *slot = Some(handle);
        Ok(idx)
    }

    /// Open an installed add-on-content RomFS file by AOC index. DLC
    /// remains a separate namespace and does not shadow base/update/mod paths.
    pub fn open_dlc_file(&mut self, dlc_index: u32, path: &str) -> Result<usize, u64> {
        let Some(MountedFileSystem::Composed(mounted)) = self.romfs.as_ref() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        let handle = OpenFileHandle::Dlc(
            mounted.open_dlc_file(dlc_index, path).map_err(map_layered_error)?
        );
        let Some((index, slot)) = self.open_files.iter_mut().enumerate().find(|(_, slot)| slot.is_none()) else {
            return Err(RESULT_FS_UNSUPPORTED_OPERATION);
        };
        *slot = Some(handle);
        Ok(index)
    }

    pub fn read_file(&self, file_slot: usize, offset: i64, out: &mut [u8]) -> Result<u64, u64> {
        let Some(romfs) = self.romfs.as_ref() else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        let Some(Some(handle)) = self.open_files.get(file_slot) else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        if offset < 0 || out.len() > MAX_ROMFS_READ_BYTES {
            return Err(RESULT_FS_OUT_OF_RANGE);
        }
        match (romfs, handle) {
            (MountedFileSystem::RomFs(reader), OpenFileHandle::RomFs(handle)) => reader
                .read_file_at(*handle, offset as u64, out)
                .map(|n| n as u64)
                .map_err(|_| RESULT_FS_OUT_OF_RANGE),
            (MountedFileSystem::Composed(_), OpenFileHandle::Layered(handle))
            | (MountedFileSystem::Composed(_), OpenFileHandle::Dlc(handle)) => handle
                .read_at(offset as u64, out)
                .map(|n| n as u64)
                .map_err(|_| RESULT_FS_OUT_OF_RANGE),
            _ => Err(RESULT_FS_UNSUPPORTED_OPERATION),
        }
    }

    pub fn file_size(&self, file_slot: usize) -> Result<u64, u64> {
        let Some(Some(handle)) = self.open_files.get(file_slot) else {
            return Err(RESULT_FS_TARGET_NOT_FOUND);
        };
        Ok(match handle {
            OpenFileHandle::RomFs(handle) => handle.byte_len,
            OpenFileHandle::Layered(handle) | OpenFileHandle::Dlc(handle) => handle.len(),
        })
    }

    pub fn close_file(&mut self, file_slot: usize) {
        if let Some(slot) = self.open_files.get_mut(file_slot) {
            *slot = None;
        }
    }
}


fn map_romfs_error(error: RomFsError) -> u64 {
    match error {
        RomFsError::PathNotFound => RESULT_FS_PATH_NOT_FOUND,
        _ => RESULT_FS_OUT_OF_RANGE,
    }
}

fn map_layered_error(error: LayeredFsError) -> u64 {
    match error {
        LayeredFsError::NotFound => RESULT_FS_PATH_NOT_FOUND,
        _ => RESULT_FS_OUT_OF_RANGE,
    }
}

pub const fn abi_self_check() -> bool {
    FSP_CMD_OPEN_DATA_STORAGE_BY_CURRENT_PROCESS == 200
        && FSP_CMD_OPEN_DATA_STORAGE_BY_DATA_ID == 202
        && ISTORAGE_CMD_READ == 0
        && ISTORAGE_CMD_GET_SIZE == 4
}


#[cfg(test)]
mod mounted_title_tests {
    use super::*;
    use crate::mounted_title_fs::MountedTitleFileSystem;
    use crate::romfs::build_test_romfs;

    fn reader(files: &[(&str, &[u8])]) -> Arc<RomFsReader> {
        Arc::new(RomFsReader::open(Arc::new(build_test_romfs(files))).unwrap())
    }

    fn read_all(fsp: &FspServiceState, slot: usize) -> Vec<u8> {
        let mut output = vec![0; fsp.file_size(slot).unwrap() as usize];
        let count = fsp.read_file(slot, 0, &mut output).unwrap() as usize;
        output.truncate(count);
        output
    }

    #[test]
    fn fsp_opens_dlc_files_in_a_separate_namespace() {
        let base = reader(&[("base.bin", b"base")]);
        let dlc = reader(&[("aoc.bin", b"dlc-content")]);
        let mounted = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            None,
            vec![],
            vec![(7, dlc)],
        ).unwrap();

        let mut fsp = FspServiceState::new();
        fsp.attach_mounted_title_filesystem(mounted);

        assert_eq!(fsp.entry_type("aoc.bin"), Err(RESULT_FS_PATH_NOT_FOUND));
        let dlc_file = fsp.open_dlc_file(7, "aoc.bin").unwrap();
        assert_eq!(read_all(&fsp, dlc_file), b"dlc-content");
        fsp.close_file(dlc_file);
        assert_eq!(fsp.open_dlc_file(8, "aoc.bin"), Err(RESULT_FS_PATH_NOT_FOUND));
    }

    #[test]
    fn fsp_promotes_base_only_romfs_when_verified_dlc_is_attached() {
        let base = reader(&[("base.bin", b"base-only")]);
        let dlc = reader(&[("aoc.bin", b"dlc-only")]);
        let mut fsp = FspServiceState::new();
        // Model the ordinary no-update title-load path.
        fsp.romfs = Some(MountedFileSystem::RomFs((*base).clone()));

        fsp.attach_verified_dlc_reader(
            0x0100_0000_0000_0000,
            12,
            dlc,
        ).unwrap();

        let base_file = fsp.open_file("base.bin").unwrap();
        assert_eq!(read_all(&fsp, base_file), b"base-only");
        fsp.close_file(base_file);

        assert_eq!(fsp.entry_type("aoc.bin"), Err(RESULT_FS_PATH_NOT_FOUND));
        let dlc_file = fsp.open_dlc_file(12, "aoc.bin").unwrap();
        assert_eq!(read_all(&fsp, dlc_file), b"dlc-only");
        fsp.close_file(dlc_file);
        assert_eq!(fsp.open_dlc_file(13, "aoc.bin"), Err(RESULT_FS_PATH_NOT_FOUND));
    }

    #[test]
    fn fsp_opens_authenticated_dlc_storage_by_data_title_id() {
        use crate::romfs::build_test_romfs;

        let base_title_id = 0x0100_0000_0000_0000;
        let dlc_index = 12;
        let dlc_title_id = base_title_id + crate::title_catalog::TITLE_ID_DLC_BASE_OFFSET
            + dlc_index as u64;
        let base = reader(&[("base.bin", b"base")]);
        let dlc_bytes = build_test_romfs(&[("dlc.bin", b"verified-dlc-storage")]);
        let dlc = Arc::new(RomFsReader::open(Arc::new(dlc_bytes.clone())).unwrap());

        let mut fsp = FspServiceState::new();
        fsp.romfs = Some(MountedFileSystem::RomFs((*base).clone()));
        fsp.attach_verified_dlc_reader(base_title_id, dlc_index, dlc).unwrap();

        assert!(fsp.can_open_data_storage_by_data_id(4, dlc_title_id));
        assert!(fsp.can_open_data_storage_by_data_id(6, dlc_title_id));
        assert!(!fsp.can_open_data_storage_by_data_id(0, dlc_title_id));
        assert!(!fsp.can_open_data_storage_by_data_id(4, dlc_title_id + 1));
        assert!(!fsp.can_open_data_storage_by_data_id(4, dlc_title_id + 0x1000));
        assert_eq!(fsp.data_storage_size(Some(dlc_title_id)), Some(dlc_bytes.len() as u64));

        let mut actual = vec![0u8; 32];
        fsp.read_data_storage(Some(dlc_title_id), 0, &mut actual).unwrap();
        assert_eq!(actual, dlc_bytes[..32]);
    }

    #[test]
    fn fsp_reads_staged_directory_mod_after_promoting_base_only_mount() {
        use crate::layered_fs::DirectoryReadOnlyLayer;
        use std::fs;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "peanuts-fsp-layeredfs-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("shared.bin"), b"directory-mod").unwrap();

        let base_title_id = 0x0100_0000_0000_0000;
        let base = reader(&[
            ("shared.bin", b"base"),
            ("base-only.bin", b"base-data"),
        ]);
        let mut fsp = FspServiceState::new();
        // This is the normal launch shape when the title has no BKTR update.
        fsp.romfs = Some(MountedFileSystem::RomFs((*base).clone()));

        let mod_layer = Arc::new(DirectoryReadOnlyLayer::open(&root).unwrap());
        fsp.attach_layeredfs_mod(base_title_id, mod_layer.clone()).unwrap();

        let shared = fsp.open_file("shared.bin").unwrap();
        assert_eq!(read_all(&fsp, shared), b"directory-mod");
        fsp.close_file(shared);

        let base_only = fsp.open_file("base-only.bin").unwrap();
        assert_eq!(read_all(&fsp, base_only), b"base-data");
        fsp.close_file(base_only);

        assert_eq!(
            fsp.attach_layeredfs_mod(base_title_id + 0x1000, mod_layer),
            Err(RESULT_FS_TARGET_NOT_FOUND),
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fsp_guest_file_access_uses_mod_update_base_mount_precedence() {
        let base = reader(&[
            ("shared.bin", b"base"),
            ("base-only.bin", b"base-data"),
        ]);
        let update = reader(&[
            ("shared.bin", b"update"),
            ("update-only.bin", b"update-data"),
        ]);
        let user_mod = reader(&[("shared.bin", b"mod")]);
        let mounted = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            Some(update),
            vec![user_mod],
            vec![],
        ).unwrap();

        let mut fsp = FspServiceState::new();
        fsp.attach_mounted_title_filesystem(mounted);

        let shared = fsp.open_file("shared.bin").unwrap();
        assert_eq!(read_all(&fsp, shared), b"mod");
        fsp.close_file(shared);

        let update_only = fsp.open_file("update-only.bin").unwrap();
        assert_eq!(read_all(&fsp, update_only), b"update-data");
        fsp.close_file(update_only);

        let base_only = fsp.open_file("base-only.bin").unwrap();
        assert_eq!(read_all(&fsp, base_only), b"base-data");
        fsp.close_file(base_only);

        assert_eq!(fsp.entry_type("shared.bin"), Ok(RomFsEntryType::File));
        assert_eq!(fsp.open_file("not-installed.bin"), Err(RESULT_FS_PATH_NOT_FOUND));
    }
}
