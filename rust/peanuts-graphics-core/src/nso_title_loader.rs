//! Verified NCA/PFS0 entry to Rust NSO guest loader integration.
//!
//! This API accepts only an NcaVerifiedDataSource, parses PFS0 from that exact
//! integrity-verified data view, obtains a bounded entry source, parses NSO0,
//! then invokes the transactional NSO mapper. It does not resolve title rights,
//! NPDM, MOD0, relocations, process services, or Horizon process startup.

use crate::{
    guest_memory::GuestMemory,
    nca_fs_header::NcaVerifiedDataSource,
    mod0::{parse_loaded_nso_dynamic_metadata, Mod0Error, Mod0ImageMetadata},
    nso::{NsoArchive, NsoError},
    nso_loader::{load_nso_module, LoadedNsoModule, NsoLoadError},
    nso_mod0::{parse_nso_mod0, NsoMod0Error, NsoMod0Metadata},
    package::pfs0::{Pfs0Archive, Pfs0Error},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoTitleLoadError {
    Pfs0(Pfs0Error),
    Nso(NsoError),
    Mod0(NsoMod0Error),
    DynamicMetadata(Mod0Error),
    GuestLoad(NsoLoadError),
}

impl From<Pfs0Error> for NsoTitleLoadError {
    fn from(value: Pfs0Error) -> Self { Self::Pfs0(value) }
}

impl From<NsoError> for NsoTitleLoadError {
    fn from(value: NsoError) -> Self { Self::Nso(value) }
}

impl From<NsoLoadError> for NsoTitleLoadError {
    fn from(value: NsoLoadError) -> Self { Self::GuestLoad(value) }
}

/// Loaded NSO module with its bounds-checked base MOD0 metadata.
/// The offsets remain image-relative; no relocation is performed here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModuleWithMod0 {
    pub module: LoadedNsoModule,
    pub mod0: NsoMod0Metadata,
}

/// A mapped NSO together with the discovered base MOD0 header and parsed
/// ELF64 dynamic metadata. RELA/RELR records are validated and exposed but
/// relocations are not yet applied and imported symbols are not resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModuleWithDynamicMetadata {
    pub module: LoadedNsoModule,
    pub mod0: NsoMod0Metadata,
    pub dynamic: Mod0ImageMetadata,
}

fn rollback_loaded_module(memory: &mut GuestMemory, module: &LoadedNsoModule) {
    // Reverse the mapping order used by load_nso_module.
    for base in [
        module.bss_address,
        module.data_address,
        module.rodata_address,
        Some(module.text_address),
    ]
    .into_iter()
    .flatten()
    {
        let _ = memory.unmap(base);
    }
}


/// Discovers and validates MOD0 before transactionally mapping a named NSO
/// from an integrity-verified ExeFS/PFS0 view. The MOD0 result is returned as
/// image-relative addresses for the later dynamic-relocation stage.
pub fn load_nso_entry_with_mod0_from_verified_nca_pfs0(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModuleWithMod0, NsoTitleLoadError> {
    let pfs0 = Pfs0Archive::parse(verified_data)?;
    let entry_source = pfs0.entry_source(entry_name)?;
    let nso = NsoArchive::parse(&entry_source)?;
    let mod0 = parse_nso_mod0(&nso).map_err(NsoTitleLoadError::Mod0)?;
    let module = load_nso_module(&nso, memory, module_base)?;
    Ok(LoadedNsoModuleWithMod0 { module, mod0 })
}

/// Loads a named NSO, discovers its base MOD0 header from the archive,
/// maps it transactionally, and parses the ELF64 dynamic table/RELA/RELR
/// metadata from the mapped guest image. If the post-map metadata validation
/// fails, every mapping created for the module is rolled back.
pub fn load_nso_entry_with_dynamic_metadata_from_verified_nca_pfs0(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModuleWithDynamicMetadata, NsoTitleLoadError> {
    let pfs0 = Pfs0Archive::parse(verified_data)?;
    let entry_source = pfs0.entry_source(entry_name)?;
    let nso = NsoArchive::parse(&entry_source)?;
    let mod0 = parse_nso_mod0(&nso).map_err(NsoTitleLoadError::Mod0)?;
    let module = load_nso_module(&nso, memory, module_base)?;

    let dynamic = match parse_loaded_nso_dynamic_metadata(memory, &module, &mod0) {
        Ok(metadata) => metadata,
        Err(error) => {
            rollback_loaded_module(memory, &module);
            return Err(NsoTitleLoadError::DynamicMetadata(error));
        }
    };

    Ok(LoadedNsoModuleWithDynamicMetadata {
        module,
        mod0,
        dynamic,
    })
}

/// Loads a named NSO entry from an NCA section that has already passed its
/// internal SHA-256 hash-tree verification.
///
/// The typed verified source ensures PFS0 parsing cannot accidentally be
/// performed on an arbitrary unverified byte stream through this entry point.
/// Both PFS0 and NSO entries remain bounded ReadAt views; uncompressed NSO
/// segments stream directly into guest memory and compressed segments use the
/// budgeted LZ4 path.
pub fn load_nso_entry_from_verified_nca_pfs0(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, NsoTitleLoadError> {
    let pfs0 = Pfs0Archive::parse(verified_data)?;
    let entry_source = pfs0.entry_source(entry_name)?;
    let nso = NsoArchive::parse(&entry_source)?;
    Ok(load_nso_module(&nso, memory, module_base)?)
}

/// Fixed integration contract check for the NCA -> PFS0 -> NSO -> guest path.
pub fn abi_self_check() -> bool {
    core::mem::size_of::<usize>() == 8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        guest_memory::MemoryError,
        nca_fs_header::{
            verify_nca_section_and_open_pfs0, NCA_FS_HEADER_SIZE, NCA_SECTOR_SIZE,
            ENCRYPTION_NONE, HASH_TYPE_HIERARCHICAL_SHA256,
            NcaFsHeaderError, NcaFsType, NcaMetadataHashType,
            SUPPORTED_FS_HEADER_VERSION,
        },
        nca_section_integrity::NcaFileSystemInfoFfi,
        package::SliceSource,
        sha256,
    };

    const SECTION_OFFSET: usize = 0xC00;
    const SECTION_SIZE: usize = 0x5000;
    const DATA_REGION_OFFSET: usize = 0x1000;
    const DATA_REGION_SIZE: usize = 0x805;
    const HASH_REGION_OFFSET: usize = 0x200;
    const HASH_BLOCK_SIZE: usize = 0x400;

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn make_nso() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x10c];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, 0x38); // SHA-256 checks for all three segments

        put32(&mut bytes, 0x10, 0x100);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, 4);

        put32(&mut bytes, 0x20, 0x104);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, 4);

        put32(&mut bytes, 0x30, 0x108);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, 4);
        put32(&mut bytes, 0x3c, 0x80);

        bytes[0x100..0x104].copy_from_slice(b"TEXT");
        bytes[0x104..0x108].copy_from_slice(b"RODT");
        bytes[0x108..0x10c].copy_from_slice(b"DATA");

        for index in 0..3 {
            let file_offset = 0x100 + index * 4;
            let digest = sha256::digest(&bytes[file_offset..file_offset + 4]);
            let hash_offset = 0xa0 + index * 0x20;
            bytes[hash_offset..hash_offset + 0x20].copy_from_slice(&digest);
        }
        bytes
    }

    fn make_pfs0_data(nso: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; DATA_REGION_SIZE];
        data[..4].copy_from_slice(b"PFS0");
        put32(&mut data, 4, 1);
        put32(&mut data, 8, 9);

        let entry = 0x10;
        put64(&mut data, entry, 0);
        put64(&mut data, entry + 8, nso.len() as u64);
        put32(&mut data, entry + 16, 0);

        let strings_offset = 0x10 + 0x18;
        data[strings_offset..strings_offset + 9].copy_from_slice(b"main.nso\0");
        let file_data_offset = strings_offset + 9;
        data[file_data_offset..file_data_offset + nso.len()].copy_from_slice(nso);
        data
    }

    fn update_integrity_hashes(
        fs_header: &mut [u8; NCA_FS_HEADER_SIZE],
        storage: &mut [u8],
        data_start: usize,
    ) {
        let mut block_count = 0usize;
        for offset in (0..DATA_REGION_SIZE).step_by(HASH_BLOCK_SIZE) {
            let amount = core::cmp::min(HASH_BLOCK_SIZE, DATA_REGION_SIZE - offset);
            let digest = sha256::digest(&storage[data_start + offset..data_start + offset + amount]);
            let hash_start = SECTION_OFFSET + HASH_REGION_OFFSET + block_count * 32;
            storage[hash_start..hash_start + 32].copy_from_slice(&digest);
            block_count += 1;
        }

        let hash_size = block_count * 32;
        let hash_start = SECTION_OFFSET + HASH_REGION_OFFSET;
        let master = sha256::digest(&storage[hash_start..hash_start + hash_size]);
        fs_header[0x08..0x28].copy_from_slice(&master);
    }

    fn make_verified_nca_fixture() -> (
        [u8; NCA_FS_HEADER_SIZE],
        Vec<u8>,
        NcaFileSystemInfoFfi,
    ) {
        let mut fs_header = [0u8; NCA_FS_HEADER_SIZE];
        put16(&mut fs_header, 0, SUPPORTED_FS_HEADER_VERSION);
        fs_header[2] = NcaFsType::PartitionFs as u8;
        fs_header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        fs_header[4] = ENCRYPTION_NONE;
        fs_header[5] = NcaMetadataHashType::None as u8;
        put32(&mut fs_header, 0x28, HASH_BLOCK_SIZE as u32);
        put32(&mut fs_header, 0x2c, 2);
        put64(&mut fs_header, 0x30, HASH_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x38, 0x60);
        put64(&mut fs_header, 0x40, DATA_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x48, DATA_REGION_SIZE as u64);

        let mut storage = vec![0u8; SECTION_OFFSET + SECTION_SIZE];
        let nso = make_nso();
        let pfs0 = make_pfs0_data(&nso);
        let data_start = SECTION_OFFSET + DATA_REGION_OFFSET;
        storage[data_start..data_start + DATA_REGION_SIZE].copy_from_slice(&pfs0);
        update_integrity_hashes(&mut fs_header, &mut storage, data_start);

        let info = NcaFileSystemInfoFfi {
            start_sector: (SECTION_OFFSET / NCA_SECTOR_SIZE as usize) as u32,
            end_sector: ((SECTION_OFFSET + SECTION_SIZE) / NCA_SECTOR_SIZE as usize) as u32,
            hash_sectors: 0,
            reserved: 0,
        };
        (fs_header, storage, info)
    }

    #[test]
    fn loads_nso_from_integrity_verified_nca_pfs0_entry() {
        let (fs_header, storage, info) = make_verified_nca_fixture();
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        let loaded = load_nso_entry_from_verified_nca_pfs0(
            &verified,
            "main.nso",
            &mut memory,
            0x0600_0000,
        )
        .unwrap();

        assert_eq!(loaded.text_address, 0x0600_0000);
        assert_eq!(loaded.rodata_address, Some(0x0600_1000));
        assert_eq!(loaded.data_address, Some(0x0600_2000));
        assert_eq!(loaded.bss_address, Some(0x0600_2004));

        let mut text = [0u8; 4];
        memory.read(loaded.text_address, &mut text).unwrap();
        assert_eq!(&text, b"TEXT");
        assert_eq!(
            memory.write(loaded.text_address, b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );

        let mut rodata = [0u8; 4];
        memory.read(loaded.rodata_address.unwrap(), &mut rodata).unwrap();
        assert_eq!(&rodata, b"RODT");

        let mut data = [0u8; 4];
        memory.read(loaded.data_address.unwrap(), &mut data).unwrap();
        assert_eq!(&data, b"DATA");
    }

    #[test]
    fn missing_pfs0_entry_fails_before_guest_memory_is_changed() {
        let (fs_header, storage, info) = make_verified_nca_fixture();
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_entry_from_verified_nca_pfs0(
                &verified,
                "not-present.nso",
                &mut memory,
                0x0700_0000,
            ),
            Err(NsoTitleLoadError::Pfs0(Pfs0Error::EntryNotFound))
        );
        assert!(memory.is_empty());
    }

    #[test]
    fn corrupt_nca_section_is_rejected_before_pfs0_or_nso_loading() {
        let (fs_header, mut storage, info) = make_verified_nca_fixture();
        storage[SECTION_OFFSET + DATA_REGION_OFFSET + 0x31 + 0x100] ^= 0x80;
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let result = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        );
        assert_eq!(result.err(), Some(NcaFsHeaderError::IntegrityNotVerified));
    }

    #[test]
    fn rejects_invalid_nso_entry_without_creating_guest_mappings() {
        let (mut fs_header, mut storage, info) = make_verified_nca_fixture();
        // Replace the NSO magic, then rebuild the NCA integrity tree so the
        // container is authentic for this test and the failure is at NSO parse.
        let nso_start = SECTION_OFFSET + DATA_REGION_OFFSET + 0x10 + 0x18 + 9;
        storage[nso_start..nso_start + 4].copy_from_slice(b"BAD!");
        update_integrity_hashes(&mut fs_header, &mut storage, SECTION_OFFSET + DATA_REGION_OFFSET);

        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        assert_eq!(
            load_nso_entry_from_verified_nca_pfs0(
                &verified,
                "main.nso",
                &mut memory,
                0x0800_0000,
            ),
            Err(NsoTitleLoadError::Nso(NsoError::InvalidMagic))
        );
        assert!(memory.is_empty());
    }
}
