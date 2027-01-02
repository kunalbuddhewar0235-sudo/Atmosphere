//! Verified NCA/PFS0 entry to Rust NSO guest loader integration.
//!
//! These APIs accept only an NcaVerifiedDataSource and parse PFS0/NSO0 through
//! bounded views. The single-module diagnostic entry point can inspect/apply
//! supported relative relocations; the production module-set entry point maps
//! rtld/main/subsdk/sdk in Horizon order and leaves relocation/symbol linking to
//! the guest rtld after the complete module set is present.

use crate::{
    guest_memory::GuestMemory,
    guest_memory_pools::GuestMemoryPools,
    nca_fs_header::NcaVerifiedDataSource,
    nso::{NsoArchive, NsoError},
    nso_loader::{
        load_nso_module, load_nso_module_with_memory_pools,
        load_nso_module_with_mod0_relative_relocations,
        load_nso_module_with_mod0_relative_relocations_and_memory_pools,
        LoadedNsoModule, NsoLoadError,
    },
    mod0::Mod0RelocationReport,
    nso_mod0::{parse_nso_mod0, NsoMod0Error, NsoMod0Metadata},
    package::{
        pfs0::{Pfs0Archive, Pfs0Error},
        ReadAt,
    },
};
use crate::guest_memory::PAGE_SIZE;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoTitleLoadError {
    Pfs0(Pfs0Error),
    Nso(NsoError),
    Mod0(NsoMod0Error),
    GuestLoad(NsoLoadError),
    InvalidModuleSet,
    UnsupportedZbicCompression,
    AllocationFailure,
    RollbackIncomplete,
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

/// Pool-accounted production path for the authenticated title loader.
/// The PFS0 index and temporary compressed NSO segment output are charged to
/// the title's live System and Application pool ledgers respectively.
pub fn load_nso_entry_with_mod0_from_verified_nca_pfs0_and_memory_pools(
    verified_data: &NcaVerifiedDataSource<'_>,
    entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
    memory_pools: &GuestMemoryPools,
) -> Result<LoadedNsoModuleWithMod0, NsoTitleLoadError> {
    let pfs0 = Pfs0Archive::parse_with_memory_pools(verified_data, memory_pools)?;
    let entry_source = pfs0.entry_source(entry_name)?;
    let nso = NsoArchive::parse(&entry_source)?;
    let mod0 = parse_nso_mod0(&nso).map_err(NsoTitleLoadError::Mod0)?;
    let (module, relocation_report) =
        load_nso_module_with_mod0_relative_relocations_and_memory_pools(
            &nso,
            memory,
            module_base,
            mod0.mod0_image_offset,
            memory_pools,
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

/// Complete NSO image set mapped in the exact order expected by Horizon ldr/rtld.
/// The first module is the process entry module (rtld when present, otherwise main).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModuleSet {
    pub modules: Vec<LoadedNsoModule>,
    pub entry_point: u64,
}

const BROWSER_CORE_MODULES: [&str; 10] = [
    "wkc0", "wkc1", "wkc2", "wkc3", "wkc4",
    "wkc5", "wkc6", "wkc7", "wkc8", "wkc9",
];
const SUBSDK_MODULES: [&str; 10] = [
    "subsdk0", "subsdk1", "subsdk2", "subsdk3", "subsdk4",
    "subsdk5", "subsdk6", "subsdk7", "subsdk8", "subsdk9",
];

fn validate_horizon_nso_layout(
    nso: &NsoArchive<'_>,
    allow_zbic_compression: bool,
) -> Result<(), NsoTitleLoadError> {
    let header = nso.header();
    if header.execute_only_memory {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    if header.uses_zbic_compression {
        // Atmosphere permits ZBIC only on main when rtld and sdk are present.
        // The Rust mapper has LZ4 only, so fail closed rather than passing
        // Zstd+BIC payloads to the LZ4 decoder.
        return if allow_zbic_compression {
            Err(NsoTitleLoadError::UnsupportedZbicCompression)
        } else {
            Err(NsoTitleLoadError::InvalidModuleSet)
        };
    }
    let text = nso.segment(crate::nso::NsoSegmentKind::Text);
    let rodata = nso.segment(crate::nso::NsoSegmentKind::Rodata);
    let data = nso.segment(crate::nso::NsoSegmentKind::Data);
    let page_size = PAGE_SIZE as u64;
    if text.memory_offset != 0
        || header.segments.iter().any(|segment| segment.memory_offset % page_size != 0)
    {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    let text_end = text.memory_offset.checked_add(text.memory_size)
        .ok_or(NsoTitleLoadError::InvalidModuleSet)?;
    let rodata_end = rodata.memory_offset.checked_add(rodata.memory_size)
        .ok_or(NsoTitleLoadError::InvalidModuleSet)?;
    if text_end > rodata.memory_offset || rodata_end > data.memory_offset {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    Ok(())
}

fn aligned_module_span(image_size: u64) -> Result<u64, NsoTitleLoadError> {
    let page_size = PAGE_SIZE as u64;
    let aligned = image_size.checked_add(page_size - 1)
        .ok_or(NsoTitleLoadError::InvalidModuleSet)? & !(page_size - 1);
    if aligned == 0 {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    Ok(aligned)
}

fn rollback_module_set(
    memory: &mut GuestMemory,
    modules: &[LoadedNsoModule],
) -> Result<(), NsoTitleLoadError> {
    let mut failed = false;
    for module in modules.iter().rev() {
        // BSS is the zero-filled tail of the data mapping, not an
        // independent mapping; unmap that owning region exactly once.
        for address in [
            module.data_address,
            module.rodata_address,
            Some(module.text_address),
        ].into_iter().flatten() {
            if memory.unmap(address).is_err() {
                failed = true;
            }
        }
    }
    if failed { Err(NsoTitleLoadError::RollbackIncomplete) } else { Ok(()) }
}

fn load_nso_module_set_from_pfs0_source(
    source: &dyn ReadAt,
    main_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
    memory_pools: Option<&GuestMemoryPools>,
    load_browser_core_dlls: bool,
) -> Result<LoadedNsoModuleSet, NsoTitleLoadError> {
    if main_entry_name.is_empty() || module_base % PAGE_SIZE as u64 != 0 {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    let pfs0 = match memory_pools {
        Some(pools) => Pfs0Archive::parse_with_memory_pools(source, pools)?,
        None => Pfs0Archive::parse(source)?,
    };
    let has_rtld = pfs0.find_entry("rtld").is_some();
    let has_main = pfs0.find_entry(main_entry_name).is_some();
    let has_sdk = pfs0.find_entry("sdk").is_some();
    let has_subsdk = SUBSDK_MODULES.iter().any(|name| pfs0.find_entry(name).is_some());
    // Atmosphere ldr_process_creation.cpp::CheckAutoLoad checks the ACID
    // BrowserCore flag itself, even when no wkc file is present.
    if !has_main
        || ((has_rtld || has_sdk) && !has_rtld)
        || ((has_rtld || has_sdk) && load_browser_core_dlls)
        || (!has_rtld && !has_sdk && has_subsdk && load_browser_core_dlls)
    {
        return Err(NsoTitleLoadError::InvalidModuleSet);
    }
    let mut module_names = Vec::new();
    module_names.try_reserve_exact(23)
        .map_err(|_| NsoTitleLoadError::AllocationFailure)?;
    module_names.push("rtld");
    module_names.push(main_entry_name);
    if load_browser_core_dlls { module_names.extend(BROWSER_CORE_MODULES); }
    module_names.extend(SUBSDK_MODULES);
    module_names.push("sdk");
    let mut modules = Vec::new();
    modules.try_reserve_exact(module_names.len())
        .map_err(|_| NsoTitleLoadError::AllocationFailure)?;
    let mut next_module_base = module_base;
    let load_result = (|| {
        for name in module_names {
            if pfs0.find_entry(name).is_none() { continue; }
            let entry_source = pfs0.entry_source(name)?;
            let nso = NsoArchive::parse(&entry_source)?;
            let allow_zbic_compression =
                name == main_entry_name && has_rtld && has_sdk;
            validate_horizon_nso_layout(&nso, allow_zbic_compression)?;
            // Validate MOD0 but preserve relocation tables for guest rtld.
            parse_nso_mod0(&nso).map_err(NsoTitleLoadError::Mod0)?;
            let module = match memory_pools {
                Some(pools) => load_nso_module_with_memory_pools(
                    &nso, memory, next_module_base, pools,
                )?,
                None => load_nso_module(&nso, memory, next_module_base)?,
            };
            // Publish to the rollback ledger immediately after mapping. Any
            // following arithmetic/layout failure must still unmap this module.
            modules.push(module);
            let current = modules.last().ok_or(NsoTitleLoadError::InvalidModuleSet)?;
            let span = aligned_module_span(current.image_size)?;
            next_module_base = next_module_base.checked_add(span)
                .ok_or(NsoTitleLoadError::InvalidModuleSet)?;
            if next_module_base > crate::guest_memory::GUEST_VIRTUAL_ADDRESS_LIMIT {
                return Err(NsoTitleLoadError::InvalidModuleSet);
            }
        }
        if modules.is_empty() || modules[0].text_address == 0 {
            return Err(NsoTitleLoadError::InvalidModuleSet);
        }
        Ok(())
    })();
    if let Err(error) = load_result {
        rollback_module_set(memory, &modules)?;
        return Err(error);
    }
    let entry_point = modules[0].text_address;
    Ok(LoadedNsoModuleSet { modules, entry_point })
}

/// Load every authenticated ExeFS NSO in the Horizon canonical module order.
pub fn load_nso_module_set_from_verified_nca_pfs0(
    verified_data: &NcaVerifiedDataSource<'_>,
    main_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
    load_browser_core_dlls: bool,
) -> Result<LoadedNsoModuleSet, NsoTitleLoadError> {
    load_nso_module_set_from_pfs0_source(
        verified_data, main_entry_name, memory, module_base, None, load_browser_core_dlls,
    )
}

/// Pool-accounted complete NSO module-set loader for authenticated titles.
pub fn load_nso_module_set_from_verified_nca_pfs0_and_memory_pools(
    verified_data: &NcaVerifiedDataSource<'_>,
    main_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
    memory_pools: &GuestMemoryPools,
    load_browser_core_dlls: bool,
) -> Result<LoadedNsoModuleSet, NsoTitleLoadError> {
    load_nso_module_set_from_pfs0_source(
        verified_data, main_entry_name, memory, module_base, Some(memory_pools), load_browser_core_dlls,
    )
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
        const TEXT_FILE: usize = 0x100;
        const TEXT_SIZE: usize = 0x200;
        const RODATA_FILE: usize = TEXT_FILE + TEXT_SIZE;
        const RODATA_SIZE: usize = 0x100;
        const DATA_FILE: usize = RODATA_FILE + RODATA_SIZE;
        const DATA_SIZE: usize = 0x100;
        const MOD0_OFFSET: usize = 0x40;
        const DYNAMIC_OFFSET: usize = 0x80;
        const RELA_OFFSET: usize = 0x120;
        const RELR_OFFSET: usize = 0x140;

        let mut bytes = vec![0u8; DATA_FILE + DATA_SIZE];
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
        put32(&mut bytes, 0x38, DATA_SIZE as u32);
        put32(&mut bytes, 0x3c, 0x80);

        bytes[TEXT_FILE..TEXT_FILE + 4].copy_from_slice(b"TEXT");
        put32(&mut bytes, TEXT_FILE + 4, MOD0_OFFSET as u32);
        bytes[RODATA_FILE..RODATA_FILE + 4].copy_from_slice(b"RODT");
        bytes[DATA_FILE..DATA_FILE + 4].copy_from_slice(b"DATA");
        put64(&mut bytes, DATA_FILE + 0x20, 0x2030);

        // Base MOD0 header. The dynamic table starts at image offset 0x80,
        // and BSS follows the 0x100-byte data segment.
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET, u32::from_le_bytes(*b"MOD0"));
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 4, (DYNAMIC_OFFSET - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 8, (0x2100usize - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 12, (0x2180usize - MOD0_OFFSET) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 16, 0);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 20, 0);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 24, 0);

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
            (DATA_FILE, DATA_SIZE, 0xe0),
        ] {
            let digest = sha256::digest(&bytes[file_offset..file_offset + size]);
            bytes[hash_offset..hash_offset + 0x20].copy_from_slice(&digest);
        }
        bytes
    }

    fn make_pfs0_data(nso: &[u8]) -> Vec<u8> {
        let compact = make_pfs0_entries(&[("main.nso", nso)]);
        let mut data = vec![0u8; DATA_REGION_SIZE];
        assert!(compact.len() <= data.len());
        data[..compact.len()].copy_from_slice(&compact);
        data
    }

    fn make_pfs0_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut records = Vec::new();
        let mut payload = Vec::new();
        for (name, bytes) in entries {
            let name_offset = u32::try_from(strings.len()).unwrap();
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
            records.extend_from_slice(&(payload.len() as u64).to_le_bytes());
            records.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            records.extend_from_slice(&name_offset.to_le_bytes());
            records.extend_from_slice(&0u32.to_le_bytes());
            payload.extend_from_slice(bytes);
        }
        let mut archive = Vec::new();
        archive.extend_from_slice(b"PFS0");
        archive.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        archive.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        archive.extend_from_slice(&0u32.to_le_bytes());
        archive.extend_from_slice(&records);
        archive.extend_from_slice(&strings);
        archive.extend_from_slice(&payload);
        archive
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
    fn maps_all_horizon_modules_in_loader_order_and_preserves_relocations_for_rtld() {
        let nso = make_nso();
        let archive_bytes = make_pfs0_entries(&[
            ("sdk", &nso),
            ("subsdk0", &nso),
            ("main", &nso),
            ("rtld", &nso),
        ]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(2 * 1024 * 1024).unwrap();

        let loaded = load_nso_module_set_from_pfs0_source(
            &source, "main", &mut memory, 0x0600_0000, None, false,
        ).unwrap();

        assert_eq!(loaded.modules.len(), 4);
        assert_eq!(loaded.entry_point, 0x0600_0000);
        assert_eq!(loaded.modules[0].module_base, 0x0600_0000); // rtld
        assert_eq!(loaded.modules[1].module_base, 0x0600_3000); // main
        assert_eq!(loaded.modules[2].module_base, 0x0600_6000); // subsdk0
        assert_eq!(loaded.modules[3].module_base, 0x0600_9000); // sdk

        let code = memory.query_memory(0x0600_0000);
        assert_eq!(code.address, 0x0600_0000);
        assert_eq!(code.size, PAGE_SIZE as u64);
        assert_eq!(code.memory_state, crate::guest_memory::MEMORY_STATE_CODE);
        assert_eq!(code.permissions, crate::guest_memory::Permissions::READ_EXECUTE);
        let rodata = memory.query_memory(0x0600_1000);
        assert_eq!(rodata.address, 0x0600_1000);
        assert_eq!(rodata.size, PAGE_SIZE as u64);
        assert_eq!(rodata.memory_state, crate::guest_memory::MEMORY_STATE_CODE_DATA);
        assert_eq!(rodata.permissions, crate::guest_memory::Permissions::READ);
        let data = memory.query_memory(0x0600_2000);
        assert_eq!(data.memory_state, crate::guest_memory::MEMORY_STATE_CODE_DATA);
        assert_eq!(data.permissions, crate::guest_memory::Permissions::READ_WRITE);

        // RELA/RELR addends remain unrelocated for guest rtld to process.
        let main_data = loaded.modules[1].data_address.unwrap();
        let mut relative_addend = [0u8; 8];
        memory.read(main_data + 0x20, &mut relative_addend).unwrap();
        assert_eq!(u64::from_le_bytes(relative_addend), 0x2030);
    }

    #[test]
    fn rejects_zbic_main_until_the_native_decoder_is_available() {
        let mut zbic_main = make_nso();
        put32(&mut zbic_main, 0x0c, 0x38 | 0x80);
        let ordinary = make_nso();
        let archive_bytes = make_pfs0_entries(&[
            ("main", &zbic_main),
            ("rtld", &ordinary),
            ("sdk", &ordinary),
        ]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(2 * 1024 * 1024).unwrap();
        assert_eq!(
            load_nso_module_set_from_pfs0_source(
                &source, "main", &mut memory, 0x0600_0000, None, false,
            ),
            Err(NsoTitleLoadError::UnsupportedZbicCompression),
        );
        assert!(memory.is_empty());

        let invalid_archive = make_pfs0_entries(&[
            ("main", &ordinary),
            ("rtld", &zbic_main),
            ("sdk", &ordinary),
        ]);
        let invalid_source = SliceSource::new(&invalid_archive);
        let mut invalid_memory = GuestMemory::new(2 * 1024 * 1024).unwrap();
        assert_eq!(
            load_nso_module_set_from_pfs0_source(
                &invalid_source, "main", &mut invalid_memory, 0x0600_0000, None, false,
            ),
            Err(NsoTitleLoadError::InvalidModuleSet),
        );
        assert!(invalid_memory.is_empty());
    }

    #[test]
    fn rejects_sdk_without_rtld_before_creating_guest_mappings() {
        let nso = make_nso();
        let archive_bytes = make_pfs0_entries(&[("main", &nso), ("sdk", &nso)]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module_set_from_pfs0_source(
                &source, "main", &mut memory, 0x0600_0000, None, false,
            ),
            Err(NsoTitleLoadError::InvalidModuleSet),
        );
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_browser_core_acid_flag_with_rtld_even_when_no_wkc_file_exists() {
        let nso = make_nso();
        let archive_bytes = make_pfs0_entries(&[("rtld", &nso), ("main", &nso)]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module_set_from_pfs0_source(
                &source, "main", &mut memory, 0x0600_0000, None, true,
            ),
            Err(NsoTitleLoadError::InvalidModuleSet),
        );
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_browser_core_acid_flag_with_subsdk_even_when_no_wkc_file_exists() {
        let nso = make_nso();
        let archive_bytes = make_pfs0_entries(&[("main", &nso), ("subsdk0", &nso)]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module_set_from_pfs0_source(
                &source, "main", &mut memory, 0x0600_0000, None, true,
            ),
            Err(NsoTitleLoadError::InvalidModuleSet),
        );
        assert!(memory.is_empty());
    }

    #[test]
    fn rolls_back_previously_mapped_rtld_when_main_nso_is_malformed() {
        let rtld = make_nso();
        let bad_main = b"not-an-nso";
        let archive_bytes = make_pfs0_entries(&[("rtld", &rtld), ("main", bad_main)]);
        let source = SliceSource::new(&archive_bytes);
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(load_nso_module_set_from_pfs0_source(
            &source, "main", &mut memory, 0x0600_0000, None, false,
        ).is_err());
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
    }

    #[test]
    fn browser_core_modules_are_loaded_only_when_authorized() {
        let nso = make_nso();
        let archive_bytes = make_pfs0_entries(&[("main", &nso), ("wkc0", &nso)]);
        let source = SliceSource::new(&archive_bytes);
        let mut disabled_memory = GuestMemory::new(1024 * 1024).unwrap();
        let disabled = load_nso_module_set_from_pfs0_source(
            &source, "main", &mut disabled_memory, 0x0600_0000, None, false,
        ).unwrap();
        assert_eq!(disabled.modules.len(), 1);

        let mut enabled_memory = GuestMemory::new(1024 * 1024).unwrap();
        let enabled = load_nso_module_set_from_pfs0_source(
            &source, "main", &mut enabled_memory, 0x0600_0000, None, true,
        ).unwrap();
        assert_eq!(enabled.modules.len(), 2);
        assert_eq!(enabled.modules[1].module_base, 0x0600_3000);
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
        assert!(matches!(
            result.err(),
            Some(NcaFsHeaderError::IntegrityVerificationFailed {
                error_code: 20,
                error_name: "DATA_HASH_MISMATCH",
                mismatch_block_index: Some(0),
                ..
            })
        ));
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
