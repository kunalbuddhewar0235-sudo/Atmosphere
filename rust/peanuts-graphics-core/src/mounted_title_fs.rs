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
use crate::memory_pools::{
    reserve_active_memory_pool, resize_active_memory_pool_lease,
    MemoryPoolKind, MemoryPoolLease,
};

use crate::layered_fs::{LayeredFileHandle, LayeredFileSystem, LayeredFsError, ReadOnlyLayer, RomFsReadOnlyLayer};
use crate::bktr::{BktrBucketInfo, BktrIndirectStorage};
use crate::package::ReadAt;
use crate::package::pfs0::Pfs0Archive;
use crate::cnmt_catalog::VerifiedPackageCatalog;
use crate::cnmt_title_loader::VerifiedCnmt;
use crate::romfs::{RomFsReader, RomFsSource};

pub const MAX_MOUNTED_TITLE_MOD_LAYERS: usize = 64;
pub const MAX_MOUNTED_TITLE_DLC_READERS: usize = 256;

pub struct MountedTitleFileSystem {
    base_title_id: u64,
    base: Arc<RomFsReader>,
    update: Option<Arc<RomFsReader>>,
    mods: Vec<Arc<dyn ReadOnlyLayer>>,
    dlc: BTreeMap<u32, Arc<RomFsReader>>,
    effective: LayeredFileSystem,
    _pool_lease: Option<MemoryPoolLease>,
}

impl MountedTitleFileSystem {
    /// Open one DLC Data NCA as a verified RomFS reader for the separate
    /// AOC namespace. Its title identity must bind to the selected base
    /// Application ID; the AOC index is supplied from the verified catalog.
    #[allow(clippy::too_many_arguments)]
    pub fn open_verified_dlc_reader(
        source: Arc<dyn ReadAt + Send + Sync>,
        archive: &Pfs0Archive<'_>,
        dlc_cnmt: &VerifiedCnmt,
        catalog: &VerifiedPackageCatalog,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        base_title_id: u64,
        content_id: &[u8; 16],
    ) -> Result<(u32, Arc<RomFsReader>), LayeredFsError> {
        let dlc_index = crate::title_catalog::dlc_index(dlc_cnmt.summary().title_id)
            .ok_or(LayeredFsError::NcaRomFs(crate::nca_romfs::NcaRomFsError::InvalidDlcTitleIdentity))?;
        let source = crate::nca_romfs::open_verified_dlc_data_romfs_from_owned_package(
            source,
            archive,
            dlc_cnmt,
            catalog,
            prod_keys_contents,
            title_keys_contents,
            base_title_id,
            content_id,
        ).map_err(LayeredFsError::NcaRomFs)?
            .ok_or(LayeredFsError::NotFound)?;
        let reader = Arc::new(RomFsReader::open(source).map_err(LayeredFsError::RomFs)?);
        Ok((dlc_index, reader))
    }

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
        if mods.len() > MAX_MOUNTED_TITLE_MOD_LAYERS
            || dlc.len() > MAX_MOUNTED_TITLE_DLC_READERS
        {
            return Err(LayeredFsError::ReadTooLarge);
        }
        let retained_bytes = mods.len()
            .checked_mul(
                core::mem::size_of::<Arc<dyn ReadOnlyLayer>>()
                    + core::mem::size_of::<Arc<RomFsReader>>()
                    + 96,
            )
            .and_then(|bytes| bytes.checked_add(
                dlc.len().checked_mul(core::mem::size_of::<(u32, Arc<RomFsReader>)>() + 64)?
            ))
            .and_then(|bytes| bytes.checked_add(core::mem::size_of::<Self>() + 128))
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(LayeredFsError::Io)?;
        let pool_lease = reserve_active_memory_pool(
            MemoryPoolKind::System,
            retained_bytes.max(1),
        ).map_err(|_| LayeredFsError::Io)?;

        let mut dlc_map = BTreeMap::new();
        for (index, reader) in dlc {
            if dlc_map.insert(index, reader).is_some() {
                return Err(LayeredFsError::Io);
            }
        }

        let mut mod_layers: Vec<Arc<dyn ReadOnlyLayer>> = Vec::new();
        mod_layers.try_reserve_exact(mods.len()).map_err(|_| LayeredFsError::Io)?;
        mod_layers.extend(mods.into_iter()
            .map(|reader| Arc::new(RomFsReadOnlyLayer::new(reader)) as Arc<dyn ReadOnlyLayer>));
        let effective = Self::compose_effective(&base, &update, &mod_layers)?;

        Ok(Self {
            base_title_id,
            base,
            update,
            mods: mod_layers,
            dlc: dlc_map,
            effective,
            _pool_lease: pool_lease,
        })
    }

    /// Compose a verified base filesystem with a BKTR-relocated update.
    ///
    /// The supplied original section, patch-data source, and metadata source
    /// must already have passed the selected NCA authentication, encryption,
    /// and patch-meta integrity gates. The metadata offset allows callers to
    /// pass either the original section view or a separately authenticated
    /// metadata view. This constructor performs the actual two-source BKTR
    /// mapping and attaches the resulting RomFS as the update layer.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_bktr_update(
        base_title_id: u64,
        base: Arc<RomFsReader>,
        original_indirectable_storage: Arc<dyn ReadAt + Send + Sync>,
        patch_data_storage: Arc<dyn ReadAt + Send + Sync>,
        indirect_metadata_storage: Arc<dyn ReadAt + Send + Sync>,
        indirect_metadata_offset: u64,
        indirect_info: BktrBucketInfo,
        mods: Vec<Arc<RomFsReader>>,
        dlc: Vec<(u32, Arc<RomFsReader>)>,
    ) -> Result<Self, LayeredFsError> {
        let update_storage = BktrIndirectStorage::open_with_metadata(
            original_indirectable_storage,
            patch_data_storage,
            indirect_metadata_storage,
            indirect_metadata_offset,
            indirect_info,
        ).map_err(LayeredFsError::Bktr)?;
        if update_storage.index().start_offset() != 0 {
            return Err(LayeredFsError::Bktr(crate::bktr::BktrError::InvalidReadRange));
        }
        let update_source: Arc<dyn RomFsSource> = Arc::new(update_storage);
        let update = Arc::new(
            RomFsReader::open(update_source).map_err(LayeredFsError::RomFs)?
        );
        Self::new(base_title_id, base, Some(update), mods, dlc)
    }

    /// Authenticate the base Program section and Update Program NCA using
    /// their respective verified CNMT/catalog snapshots, create the base
    /// indirectable storage, then map and IVFC-verify the Update's BKTR
    /// virtual RomFS before constructing the effective LayeredFS.
    ///
    /// This is the package-to-runtime BKTR mount entry point. Only the
    /// supported contiguous AES-CTR/unencrypted section path is admitted;
    /// AES-CTR-EX, patch-meta-hash, sparse and compressed variants fail closed.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_verified_nca_bktr_update(
        base_title_id: u64,
        base_reader: Arc<RomFsReader>,
        base_package_source: Arc<dyn ReadAt + Send + Sync>,
        base_archive: &Pfs0Archive<'_>,
        base_cnmt: &VerifiedCnmt,
        base_catalog: &VerifiedPackageCatalog,
        update_package_source: Arc<dyn ReadAt + Send + Sync>,
        update_archive: &Pfs0Archive<'_>,
        update_cnmt: &VerifiedCnmt,
        update_catalog: &VerifiedPackageCatalog,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        program_id_offset: u8,
        mods: Vec<Arc<RomFsReader>>,
        dlc: Vec<(u32, Arc<RomFsReader>)>,
    ) -> Result<Self, LayeredFsError> {
        let original = crate::nca_romfs::open_cnmt_program_raw_romfs_section_from_owned_package(
            base_package_source,
            base_archive,
            base_cnmt,
            base_catalog,
            prod_keys_contents,
            title_keys_contents,
            program_id_offset,
        ).map_err(LayeredFsError::NcaRomFs)?;

        let update_source = crate::nca_romfs::open_cnmt_bktr_update_romfs_from_owned_package(
            update_package_source,
            update_archive,
            update_cnmt,
            update_catalog,
            prod_keys_contents,
            title_keys_contents,
            program_id_offset,
            original,
        ).map_err(LayeredFsError::NcaRomFs)?;
        let update_reader = Arc::new(
            RomFsReader::open(update_source).map_err(LayeredFsError::RomFs)?
        );
        Self::new(base_title_id, base_reader, Some(update_reader), mods, dlc)
    }

    /// Attach an already-authenticated DLC RomFS to its isolated AOC index.
    /// Duplicate indices are rejected; the base/mod/update namespace is
    /// unchanged and DLC is never merged into the game's root.
    pub fn attach_verified_dlc_reader(
        &mut self,
        dlc_index: u32,
        reader: Arc<RomFsReader>,
    ) -> Result<(), LayeredFsError> {
        if self.dlc.contains_key(&dlc_index) {
            return Err(LayeredFsError::Io);
        }
        if self.dlc.len() >= MAX_MOUNTED_TITLE_DLC_READERS {
            return Err(LayeredFsError::ReadTooLarge);
        }
        let previous_bytes = self._pool_lease.as_ref().map_or(0, MemoryPoolLease::bytes);
        let next_bytes = previous_bytes.checked_add(
            (core::mem::size_of::<(u32, Arc<RomFsReader>)>() + 64) as u64
        ).ok_or(LayeredFsError::Io)?;
        resize_active_memory_pool_lease(
            &mut self._pool_lease,
            MemoryPoolKind::System,
            next_bytes,
        ).map_err(|_| LayeredFsError::Io)?;
        self.dlc.insert(dlc_index, reader);
        Ok(())
    }

    pub fn base_title_id(&self) -> u64 { self.base_title_id }
    pub fn has_update_layer(&self) -> bool { self.update.is_some() }
    pub fn mod_layer_count(&self) -> usize { self.mods.len() }
    pub fn dlc_indices(&self) -> impl Iterator<Item = u32> + '_ { self.dlc.keys().copied() }

    fn compose_effective(
        base: &Arc<RomFsReader>,
        update: &Option<Arc<RomFsReader>>,
        mods: &[Arc<dyn ReadOnlyLayer>],
    ) -> Result<LayeredFileSystem, LayeredFsError> {
        let layer_count = mods.len() + usize::from(update.is_some()) + 1;
        if layer_count > crate::layered_fs::MAX_READ_ONLY_LAYERS {
            return Err(LayeredFsError::ReadTooLarge);
        }
        let mut layers = Vec::new();
        layers.try_reserve_exact(layer_count).map_err(|_| LayeredFsError::Io)?;
        layers.extend(mods.iter().cloned());
        if let Some(reader) = update {
            layers.push(Arc::new(RomFsReadOnlyLayer::new(reader.clone())));
        }
        layers.push(Arc::new(RomFsReadOnlyLayer::new(base.clone())));
        LayeredFileSystem::new(layers)
    }

    /// Publish a directory-backed mod as the new highest-priority layer.
    pub fn attach_mod_layer(
        &mut self,
        layer: Arc<dyn ReadOnlyLayer>,
    ) -> Result<(), LayeredFsError> {
        if self.mods.len() >= MAX_MOUNTED_TITLE_MOD_LAYERS
            || self.mods.len() + usize::from(self.update.is_some()) + 1
                >= crate::layered_fs::MAX_READ_ONLY_LAYERS
        {
            return Err(LayeredFsError::ReadTooLarge);
        }
        let previous_bytes = self._pool_lease.as_ref().map_or(0, MemoryPoolLease::bytes);
        let growth = (2 * core::mem::size_of::<Arc<dyn ReadOnlyLayer>>() + 128) as u64;
        let next_bytes = previous_bytes.checked_add(growth).ok_or(LayeredFsError::Io)?;
        resize_active_memory_pool_lease(
            &mut self._pool_lease,
            MemoryPoolKind::System,
            next_bytes,
        ).map_err(|_| LayeredFsError::Io)?;

        let mut next_mods = self.mods.clone();
        if next_mods.try_reserve(1).is_err() {
            let _ = resize_active_memory_pool_lease(
                &mut self._pool_lease,
                MemoryPoolKind::System,
                previous_bytes,
            );
            return Err(LayeredFsError::Io);
        }
        next_mods.insert(0, layer);
        let next_effective = match Self::compose_effective(&self.base, &self.update, &next_mods) {
            Ok(effective) => effective,
            Err(error) => {
                let _ = resize_active_memory_pool_lease(
                    &mut self._pool_lease,
                    MemoryPoolKind::System,
                    previous_bytes,
                );
                return Err(error);
            }
        };
        self.mods = next_mods;
        self.effective = next_effective;
        Ok(())
    }

    /// Open a path from the effective mod > update > base namespace.
    pub fn entry_type(&self, path: &str) -> Result<crate::romfs::RomFsEntryType, LayeredFsError> {
        self.effective.entry_type(path).map(|kind| match kind {
            crate::layered_fs::EntryType::File => crate::romfs::RomFsEntryType::File,
            crate::layered_fs::EntryType::Directory => crate::romfs::RomFsEntryType::Dir,
        })
    }

    pub fn open_file(&self, path: &str) -> Result<LayeredFileHandle, LayeredFsError> {
        self.effective.open_file(path)
    }

    pub fn read_directory(
        &self,
        path: &str,
    ) -> Result<Vec<crate::layered_fs::DirectoryEntry>, LayeredFsError> {
        self.effective.read_directory(path)
    }

    /// Resolve an authenticated DLC storage by its complete CNMT Title ID.
    /// The parent Application ID must match this mounted base title; an AOC
    /// index alone is never accepted as cross-title authority.
    pub fn dlc_reader_by_title_id(&self, title_id: u64) -> Option<&Arc<RomFsReader>> {
        if crate::title_catalog::base_application_id(title_id) != self.base_title_id {
            return None;
        }
        let index = crate::title_catalog::dlc_index(title_id)?;
        self.dlc.get(&index)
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
        let base = reader("shared.bin", b"base");
        let update = reader("shared.bin", b"update");
        let mod_layer = reader("shared.bin", b"mod");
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
        assert_eq!(read_all(&fs, "shared.bin"), b"mod");
    }

    #[test]
    fn update_falls_back_to_base_when_mod_does_not_override() {
        let base = reader("base-only.bin", b"base-data");
        let update = reader("update-only.bin", b"update-data");
        let fs = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            Some(update),
            vec![],
            vec![],
        ).unwrap();

        assert_eq!(read_all(&fs, "base-only.bin"), b"base-data");
        assert_eq!(read_all(&fs, "update-only.bin"), b"update-data");
    }

    #[test]
    fn dlc_files_are_separate_from_base_and_indices_are_unique() {
        let base = reader("base.bin", b"base");
        let dlc = reader("aoc.bin", b"dlc");
        let fs = MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base.clone(),
            None,
            vec![],
            vec![(3, dlc.clone())],
        ).unwrap();

        assert_eq!(fs.dlc_indices().collect::<Vec<_>>(), vec![3]);
        let handle = fs.open_dlc_file(3, "aoc.bin").unwrap();
        let mut bytes = vec![0; handle.len() as usize];
        handle.read_at(0, &mut bytes).unwrap();
        assert_eq!(bytes, b"dlc");
        assert!(fs.open_file("aoc.bin").is_err());

        assert!(MountedTitleFileSystem::new(
            0x0100_0000_0000_0000,
            base,
            None,
            vec![],
            vec![(3, dlc.clone()), (3, dlc)],
        ).is_err());
    }


    struct MemoryReadAt(Vec<u8>);
    impl ReadAt for MemoryReadAt {
        fn len(&self) -> u64 { self.0.len() as u64 }
        fn read_at(
            &self,
            offset: u64,
            output: &mut [u8],
        ) -> Result<(), crate::package::SourceReadError> {
            let start = usize::try_from(offset)
                .map_err(|_| crate::package::SourceReadError::OutOfBounds)?;
            let end = start.checked_add(output.len())
                .ok_or(crate::package::SourceReadError::OutOfBounds)?;
            let source = self.0.get(start..end)
                .ok_or(crate::package::SourceReadError::OutOfBounds)?;
            output.copy_from_slice(source);
            Ok(())
        }
    }

    #[test]
    fn bktr_update_storage_is_mounted_into_the_effective_title_namespace() {
        use crate::bktr::{
            BktrBucketHeader, BktrBucketInfo, BKTR_MAGIC, BKTR_NODE_SIZE,
        };

        let base_image = build_test_romfs(&[
            ("shared.bin", b"base"),
            ("base-only.bin", b"base-data"),
        ]);
        let update_image = build_test_romfs(&[
            ("shared.bin", b"bktr-update"),
            ("update-only.bin", b"update-data"),
        ]);

        let mut metadata = vec![0u8; BKTR_NODE_SIZE * 2];
        let put_i32 = |bytes: &mut [u8], offset: usize, value: i32| {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        };
        let put_i64 = |bytes: &mut [u8], offset: usize, value: i64| {
            bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        };
        put_i32(&mut metadata, 0, 0);
        put_i32(&mut metadata, 4, 1);
        put_i64(&mut metadata, 8, update_image.len() as i64);
        put_i64(&mut metadata, 16, 0);
        let entry_set = BKTR_NODE_SIZE;
        put_i32(&mut metadata, entry_set, 0);
        put_i32(&mut metadata, entry_set + 4, 1);
        put_i64(&mut metadata, entry_set + 8, update_image.len() as i64);
        put_i64(&mut metadata, entry_set + 16, 0);
        put_i64(&mut metadata, entry_set + 24, 0);
        put_i32(&mut metadata, entry_set + 32, 1);

        let info = BktrBucketInfo {
            offset: update_image.len() as u64,
            size: metadata.len() as u64,
            header: BktrBucketHeader {
                magic: BKTR_MAGIC,
                version: 1,
                entry_count: 1,
                reserved: 0,
            },
        };
        let mounted = MountedTitleFileSystem::new_with_bktr_update(
            0x0100_0000_0000_0000,
            Arc::new(RomFsReader::open(Arc::new(base_image.clone())).unwrap()),
            Arc::new(MemoryReadAt(base_image)),
            Arc::new(MemoryReadAt(update_image)),
            Arc::new(MemoryReadAt(metadata)),
            0,
            info,
            vec![],
            vec![],
        ).unwrap();

        assert_eq!(read_all(&mounted, "shared.bin"), b"bktr-update");
        assert_eq!(read_all(&mounted, "base-only.bin"), b"base-data");
        assert_eq!(read_all(&mounted, "update-only.bin"), b"update-data");
    }

    #[test]
    fn rejects_update_and_dlc_ids_as_base_application_ids() {
        let base = reader("base.bin", b"base");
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
