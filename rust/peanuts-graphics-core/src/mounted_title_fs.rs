//! Runtime composition boundary for a mounted title's read-only content.
//!
//! This module does not decrypt or authenticate NCAs. Callers must obtain each
//! RomFsReader from the authenticated NCA/IVFC loaders before constructing this
//! object. Update readers are layered only after the caller has applied the
//! correct update/BKTR semantics; this type deliberately does not pretend a
//! plain RomFS overlay is a substitute for BKTR relocation processing.
//!
//! Mods have highest priority, followed by the selected update filesystem, then
//! the base filesystem. DLC remains a separate AOC namespace and is never
//! merged into the base game's root.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::layered_fs::{LayeredFileHandle, LayeredFileSystem, LayeredFsError, ReadOnlyLayer, RomFsReadOnlyLayer};
use crate::romfs::RomFsReader;

pub struct MountedTitleFileSystem {
    base_title_id: u64,
    base: Arc<RomFsReader>,
    update: Option<Arc<RomFsReader>>,
    mods: Vec<Arc<RomFsReader>>,
    dlc: BTreeMap<u32, Arc<RomFsReader>>,
    effective: LayeredFileSystem,
}

impl MountedTitleFileSystem {
    /// Compose already-authenticated readers. Mods are ordered from highest to
    /// lowest user-selected priority. Duplicate DLC indices are rejected.
    pub fn new(
        base_title_id: u64,
        base: Arc<RomFsReader>,
        update: Option<Arc<RomFsReader>>,
        mods: Vec<Arc<RomFsReader>>,
        dlc: Vec<(u32, Arc<RomFsReader>)>,
    ) -> Result<Self, LayeredFsError> {
        if base_title_id == 0 || base_title_id & 0x1fff != 0 {
            return Err(LayeredFsError::InvalidPath);
        }
        let mut dlc_map = BTreeMap::new();
        for (index, reader) in dlc {
            if dlc_map.insert(index, reader).is_some() {
                return Err(LayeredFsError::Io);
            }
        }

        let mut layers: Vec<Arc<dyn ReadOnlyLayer>> =
            Vec::with_capacity(mods.len() + usize::from(update.is_some()) + 1);
        for reader in &mods {
            layers.push(Arc::new(RomFsReadOnlyLayer::new(reader.clone())));
        }
        if let Some(reader) = &update {
            layers.push(Arc::new(RomFsReadOnlyLayer::new(reader.clone())));
        }
        layers.push(Arc::new(RomFsReadOnlyLayer::new(base.clone())));
        let effective = LayeredFileSystem::new(layers)?;

        Ok(Self { base_title_id, base, update, mods, dlc: dlc_map, effective })
    }

    pub fn base_title_id(&self) -> u64 { self.base_title_id }
    pub fn has_update_layer(&self) -> bool { self.update.is_some() }
    pub fn mod_layer_count(&self) -> usize { self.mods.len() }
    pub fn dlc_indices(&self) -> impl Iterator<Item = u32> + '_ { self.dlc.keys().copied() }

    /// Open a path from the effective mod > update > base namespace.
    pub fn open_file(&self, path: &str) -> Result<LayeredFileHandle, LayeredFsError> {
        self.effective.open_file(path)
    }

    pub fn read_directory(
        &self,
        path: &str,
    ) -> Result<Vec<crate::layered_fs::DirectoryEntry>, LayeredFsError> {
        self.effective.read_directory(path)
    }

    /// Open content from a DLC package in its own AOC namespace.
    pub fn open_dlc_file(
        &self,
        index: u32,
        path: &str,
    ) -> Result<LayeredFileHandle, LayeredFsError> {
        let reader = self.dlc.get(&index).ok_or(LayeredFsError::NotFound)?;
        LayeredFileSystem::new(vec![Arc::new(RomFsReadOnlyLayer::new(reader.clone()))])?
            .open_file(path)
    }

    pub fn base_reader(&self) -> &Arc<RomFsReader> { &self.base }
}

/// ABI and namespace invariants used by the crate-wide startup self-check.
pub const fn abi_self_check() -> bool {
    core::mem::size_of::<u64>() == 8
        && core::mem::size_of::<u32>() == 4
        && crate::romfs::MAX_ROMFS_READ_BYTES == 1024 * 1024
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::romfs::build_test_romfs;

    fn reader(path: &str, bytes: &[u8]) -> Arc<RomFsReader> {
        let image = build_test_romfs(&[(path, bytes)]);
        Arc::new(RomFsReader::open(Arc::new(image)).unwrap())
    }

    fn read_all(fs: &MountedTitleFileSystem, path: &str) -> Vec<u8> {
        let handle = fs.open_file(path).unwrap();
        let mut output = vec![0; handle.len() as usize];
        let count = handle.read_at(0, &mut output).unwrap();
        output.truncate(count);
        output
    }

    #[test]
    fn mod_and_update_layers_shadow_lower_priority_files() {
        let base = reader("romfs/shared.bin", b"base");
        let update = reader("romfs/shared.bin", b"update");
        let mod_layer = reader("romfs/shared.bin", b"mod");
        let fs = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            Some(update),
            vec![mod_layer],
            vec![],
        ).unwrap();

        assert_eq!(fs.base_title_id(), 0x0100_0000_0000_0000);
        assert!(fs.has_update_layer());
        assert_eq!(fs.mod_layer_count(), 1);
        assert_eq!(read_all(&fs, "romfs/shared.bin"), b"mod");
    }

    #[test]
    fn update_falls_back_to_base_when_mod_does_not_override() {
        let base = reader("romfs/base-only.bin", b"base-data");
        let update = reader("romfs/update-only.bin", b"update-data");
        let fs = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            Some(update),
            vec![],
            vec![],
        ).unwrap();

        assert_eq!(read_all(&fs, "romfs/base-only.bin"), b"base-data");
        assert_eq!(read_all(&fs, "romfs/update-only.bin"), b"update-data");
    }

    #[test]
    fn dlc_files_are_separate_from_base_and_indices_are_unique() {
        let base = reader("romfs/base.bin", b"base");
        let dlc = reader("romfs/aoc.bin", b"dlc");
        let fs = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base.clone(),
            None,
            vec![],
            vec![(3, dlc.clone())],
        ).unwrap();

        assert_eq!(fs.dlc_indices().collect::<Vec<_>>(), vec![3]);
        let handle = fs.open_dlc_file(3, "romfs/aoc.bin").unwrap();
        let mut bytes = vec![0; handle.len() as usize];
        handle.read_at(0, &mut bytes).unwrap();
        assert_eq!(bytes, b"dlc");
        assert!(fs.open_file("romfs/aoc.bin").is_err());

        assert!(MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            None,
            vec![],
            vec![(3, dlc.clone()), (3, dlc)],
        ).is_err());
    }

    #[test]
    fn rejects_update_and_dlc_ids_as_base_application_ids() {
        let base = reader("romfs/base.bin", b"base");
        for invalid in [
            0x0100_0000_0000_0800,
            0x0100_0000_0000_1000,
        ] {
            assert!(MountedTitleFileSystem::new(
                invalid, base.clone(), None, vec![], vec![]
            ).is_err());
        }
    }
}
