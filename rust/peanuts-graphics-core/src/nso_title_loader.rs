//! Verified NCA/PFS0 entry to Rust NSO guest loader integration.
//!
//! This API accepts only an NcaVerifiedDataSource, parses PFS0 from that exact
//! integrity-verified data view, obtains a bounded entry source, parses NSO0,
//! then validates MOD0 and invokes the transactional NSO mapper with supported
//! relative RELA/RELR relocations. Symbol resolution, process services and
//! Horizon process startup remain separate work.

use crate::{
    guest_memory::GuestMemory,
    nca_fs_header::NcaVerifiedDataSource,
    nso::{NsoArchive, NsoError},
    nso_loader::{
        load_nso_module, load_nso_module_with_mod0_relative_relocations,
        LoadedNsoModule, NsoLoadError,
    },
    mod0::Mod0RelocationReport,
    nso_mod0::{parse_nso_mod0, NsoMod0Error, NsoMod0Metadata},
    package::pfs0::{Pfs0Archive, Pfs0Error},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoTitleLoadError {
    Pfs0(Pfs0Error),
    Nso(NsoError),
    Mod0(NsoMod0Error),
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

/// Loaded NSO module with validated MOD0 metadata and the relative
/// relocation pass report. The module mapper commits mapping and supported
/// RELA/RELR relocations in one rollback transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModuleWithMod0 {
    pub module: LoadedNsoModule,
    pub mod0: NsoMod0Metadata,
    pub relocation_report: Mod0RelocationReport,
}

/// Discovers MOD0, maps a named NSO and applies supported AArch64 relative
/// RELA/RELR relocations from an integrity-verified ExeFS/PFS0 view. NSO segment
/// mapping and relocation writes share one rollback transaction.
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
    let (module, relocation_report) = load_nso_module_with_mod0_relative_relocations(
        &nso,
        memory,
        module_base,
        mod0.mod0_image_offset,
    )?;
    Ok(LoadedNsoModuleWithMod0 { module, mod0, relocation_report })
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
    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn make_nso() -> Vec<u8> {
        make_nso_with_relro(false)
    }

    fn make_nso_with_relro(include_relro: bool) -> Vec<u8> {
        const TEXT_FILE: usize = 0x100;
        const TEXT_SIZE: usize = 0x200;
        const RODATA_FILE: usize = TEXT_FILE + TEXT_SIZE;
        const RODATA_SIZE: usize = 0x100;
        const DATA_FILE: usize = RODATA_FILE + RODATA_SIZE;
        const MOD0_OFFSET: usize = 0x40;
        const DYNAMIC_OFFSET: usize = 0x80;
        const RELA_OFFSET: usize = 0x120;
        const RELR_OFFSET: usize = 0x140;

        let data_size: usize = if include_relro { 0x1000 } else { 0x100 };
        let bss_start = 0x2000usize + data_size;
        let bss_end = bss_start + 0x80;
        let mut bytes = vec![0u8; DATA_FILE + data_size];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, 0x38);

        put32(&mut bytes, 0x10, TEXT_FILE as u32);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, TEXT_SIZE as u32);

        put32(&mut bytes, 0x20, RODATA_FILE as u32);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, RODATA_SIZE as u32);

        put32(&mut bytes, 0x30, DATA_FILE as u32);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, data_size as u32);
        put32(&mut bytes, 0x3c, 0x80);

        bytes[TEXT_FILE..TEXT_FILE + 4].copy_from_slice(b"TEXT");
        put32(&mut bytes, TEXT_FILE + 4, MOD0_OFFSET as u32);
        bytes[RODATA_FILE..RODATA_FILE + 4].copy_from_slice(b"RODT");
        bytes[DATA_FILE..DATA_FILE + 4].copy_from_slice(b"DATA");
        put64(&mut bytes, DATA_FILE + 0x20, 0x2030);

        // Base MOD0 header. The dynamic table starts at image offset 0x80.
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET, u32::from_le_bytes(*b"MOD0"));
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 4, (DYNAMIC_OFFSET - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 8, (bss_start - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 12, (bss_end - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 16, 0);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 20, 0);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 24, 0);

        if include_relro {
            let ext = TEXT_FILE + MOD0_OFFSET + 0x1c;
            bytes[ext..ext + 4].copy_from_slice(b"LNY0");
            put_i32(&mut bytes, ext + 4, (0x2020usize - MOD0_OFFSET) as i32);
            put_i32(&mut bytes, ext + 8, (0x2040usize - MOD0_OFFSET) as i32);
            bytes[ext + 0x0c..ext + 0x10].copy_from_slice(b"LNY1");
            put_i32(&mut bytes, ext + 0x10, (0x2000usize - MOD0_OFFSET) as i32);
            put_i32(&mut bytes, ext + 0x14, (0x3000usize - MOD0_OFFSET) as i32);
            bytes[ext + 0x18..ext + 0x1c].copy_from_slice(b"LNY2");
            put32(&mut bytes, ext + 0x1c, 1);
            put32(&mut bytes, ext + 0x20, 0);
        }

        // RELA target 0x2008 gets B + 0x2010. RELR target 0x2020
        // has the implicit addend 0x2030 stored in the data image.
        let tags = [
            (7i64, RELA_OFFSET as u64),
            (8i64, 24u64),
            (9i64, 24u64),
            (36i64, RELR_OFFSET as u64),
            (35i64, 8u64),
            (37i64, 8u64),
            (0i64, 0u64),
        ];
        for (index, (tag, value)) in tags.iter().enumerate() {
            let offset = TEXT_FILE + DYNAMIC_OFFSET + index * 0x10;
            put64(&mut bytes, offset, *tag as u64);
            put64(&mut bytes, offset + 8, *value);
        }
        put64(&mut bytes, TEXT_FILE + RELA_OFFSET, 0x2008);
        put64(&mut bytes, TEXT_FILE + RELA_OFFSET + 8, 1027);
        put64(&mut bytes, TEXT_FILE + RELA_OFFSET + 16, 0x2010);
        put64(&mut bytes, TEXT_FILE + RELR_OFFSET, 0x2020);

        for (file_offset, size, hash_offset) in [
            (TEXT_FILE, TEXT_SIZE, 0xa0),
            (RODATA_FILE, RODATA_SIZE, 0xc0),
            (DATA_FILE, data_size, 0xe0),
        ] {
            let digest = sha256::digest(&bytes[file_offset..file_offset + size]);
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
        let nso = make_nso();
        make_verified_nca_fixture_with_nso(&nso)
    }

    fn make_verified_nca_fixture_with_nso(nso: &[u8]) -> (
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
        let pfs0 = make_pfs0_data(nso);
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
        assert_eq!(loaded.bss_address, Some(0x0600_2100));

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
    fn applies_relative_rela_and_relr_before_exposing_loaded_nso() {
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

        let loaded = load_nso_entry_with_mod0_from_verified_nca_pfs0(
            &verified,
            "main.nso",
            &mut memory,
            0x0600_0000,
        ).unwrap();

        assert_eq!(loaded.mod0.mod0_image_offset, 0x40);
        assert_eq!(loaded.relocation_report.relative_applied, 1);
        assert_eq!(loaded.relocation_report.relr_applied, 1);
        assert_eq!(memory.read_u64(0x0600_2008).unwrap(), 0x0600_2010);
        assert_eq!(memory.read_u64(0x0600_2020).unwrap(), 0x0600_2030);

        let mut data_magic = [0u8; 4];
        memory.read(loaded.module.data_address.unwrap(), &mut data_magic).unwrap();
        assert_eq!(&data_magic, b"DATA");
    }

    #[test]
    fn applies_relocations_then_seals_and_locks_lny1_relro() {
        let nso = make_nso_with_relro(true);
        let (fs_header, storage, info) = make_verified_nca_fixture_with_nso(&nso);
        let section = SliceSource::new(&storage[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE]);
        let verified = verify_nca_section_and_open_pfs0(
            &fs_header,
            info,
            storage.len() as u64,
            &section,
            false,
        ).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        let loaded = load_nso_entry_with_mod0_from_verified_nca_pfs0(
            &verified,
            "main.nso",
            &mut memory,
            0x0600_0000,
        ).unwrap();

        assert_eq!(loaded.mod0.got_range.unwrap().start, 0x2020);
        assert_eq!(loaded.mod0.relro_range.unwrap().start, 0x2000);
        assert_eq!(loaded.mod0.relro_range.unwrap().end, 0x3000);
        assert_eq!(loaded.mod0.lny2_version, Some(1));
        assert_eq!(loaded.relocation_report.relative_applied, 1);
        assert_eq!(loaded.relocation_report.relr_applied, 1);

        assert_eq!(memory.read_u64(0x0600_2008).unwrap(), 0x0600_2010);
        assert_eq!(memory.read_u64(0x0600_2020).unwrap(), 0x0600_2030);
        assert_eq!(
            memory.write_u64(0x0600_2008, 0),
            Err(MemoryError::PermissionDenied)
        );
        assert_eq!(
            memory.protect(0x0600_2000, 0x1000, crate::guest_memory::Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );
        memory.write_u64(0x0600_3000, 0x55).unwrap();
        assert_eq!(memory.read_u64(0x0600_3000).unwrap(), 0x55);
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
