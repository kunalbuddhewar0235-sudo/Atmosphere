//! Transactional NSO0 module mapping into Rust-owned guest memory.
//!
//! Uncompressed segments stream into sparse guest pages with SHA-256 checks.
//! Compressed segments use the bounded LZ4 decoder. Failed loads roll back all
//! mappings created by the current operation.

use crate::guest_memory::{GuestMemory, MemoryError, Permissions, PAGE_SIZE};
use crate::guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools};
use crate::mod0::{apply_mod0_relative_relocations, Mod0Error, Mod0RelocationReport};
use crate::nso::{NsoArchive, NsoError, NsoSegmentKind};
use crate::package::{ReadAt, SourceReadError};
use crate::sha256::Sha256;

pub const NSO_LOAD_CHUNK_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoLoadError {
    Archive(NsoError),
    Memory(MemoryError),
    SourceRead(SourceReadError),
    AddressOverflow,
    AllocationFailure,
    MemoryPool(GuestMemoryPoolError),
    InvalidModuleLayout,
    HashMismatch(NsoSegmentKind),
    Mod0(Mod0Error),
}

impl From<NsoError> for NsoLoadError {
    fn from(value: NsoError) -> Self { Self::Archive(value) }
}

impl From<MemoryError> for NsoLoadError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
}

impl From<GuestMemoryPoolError> for NsoLoadError {
    fn from(value: GuestMemoryPoolError) -> Self { Self::MemoryPool(value) }
}

impl From<Mod0Error> for NsoLoadError {
    fn from(value: Mod0Error) -> Self { Self::Mod0(value) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModule {
    pub module_base: u64,
    /// Full image span from module_base through the highest segment or BSS end.
    pub image_size: u64,
    pub text_address: u64,
    pub rodata_address: Option<u64>,
    pub data_address: Option<u64>,
    pub bss_address: Option<u64>,
    pub mapped_segment_count: usize,
    pub mapped_bytes: u64,
}

fn backing_bytes_for_region(size: u64) -> Result<u64, NsoLoadError> {
    let page_size = PAGE_SIZE as u64;
    let pages = size / page_size + (if size % page_size != 0 { 1 } else { 0 });
    pages.checked_mul(page_size)
        .ok_or(NsoLoadError::Memory(MemoryError::BackingBudgetExceeded))
}

fn check_region_budget(
    memory: &GuestMemory,
    mapped_size: u64,
    initialized_size: u64,
) -> Result<(), NsoLoadError> {
    let mapped_after = memory.mapped_bytes().checked_add(mapped_size)
        .ok_or(NsoLoadError::Memory(MemoryError::BudgetExceeded))?;
    if mapped_after > memory.budget_bytes() {
        return Err(NsoLoadError::Memory(MemoryError::BudgetExceeded));
    }

    if initialized_size != 0 {
        // BSS is part of the mapped RW extent but remains demand-zero. Only
        // segment bytes actually populated from the NSO consume backing.
        let required = backing_bytes_for_region(initialized_size)?;
        let committed_after = memory.committed_bytes().checked_add(required)
            .ok_or(NsoLoadError::Memory(MemoryError::BackingBudgetExceeded))?;
        if committed_after > memory.backing_budget_bytes() {
            return Err(NsoLoadError::Memory(MemoryError::BackingBudgetExceeded));
        }
    }
    Ok(())
}

fn segment_permissions(kind: NsoSegmentKind, execute_only: bool) -> Permissions {
    match kind {
        NsoSegmentKind::Text => Permissions {
            read: !execute_only,
            write: false,
            execute: true,
        },
        NsoSegmentKind::Rodata => Permissions {
            read: true,
            write: false,
            execute: false,
        },
        NsoSegmentKind::Data => Permissions::READ_WRITE,
    }
}

fn map_region(
    memory: &mut GuestMemory,
    mapped_bases: &mut Vec<u64>,
    base: u64,
    size: u64,
    permissions: Permissions,
    initialized_size: u64,
) -> Result<(), NsoLoadError> {
    if size == 0 { return Ok(()); }
    let page_size = PAGE_SIZE as u64;
    if base % page_size != 0 {
        return Err(NsoLoadError::InvalidModuleLayout);
    }
    let aligned_size = size.checked_add(page_size - 1)
        .ok_or(NsoLoadError::AddressOverflow)?
        & !(page_size - 1);
    let host_size = usize::try_from(aligned_size)
        .map_err(|_| NsoLoadError::AddressOverflow)?;
    check_region_budget(memory, aligned_size, initialized_size)?;
    if permissions.execute {
        memory.map_code_static(base, host_size, permissions)?;
    } else {
        memory.map_code_data(base, host_size, permissions)?;
    }
    mapped_bases.push(base);
    Ok(())
}

fn verify_empty_segment(
    archive: &NsoArchive<'_>,
    kind: NsoSegmentKind,
) -> Result<(), NsoLoadError> {
    let segment = archive.segment(kind);
    if segment.compressed {
        let output = archive.decompress_lz4_segment(kind, 0)?;
        if !output.is_empty() {
            return Err(NsoLoadError::InvalidModuleLayout);
        }
    } else if segment.hash_checked && Sha256::new().finalize() != segment.sha256 {
        return Err(NsoLoadError::HashMismatch(kind));
    }
    Ok(())
}

fn populate_uncompressed_segment(
    memory: &mut GuestMemory,
    destination: u64,
    archive: &NsoArchive<'_>,
    kind: NsoSegmentKind,
) -> Result<(), NsoLoadError> {
    let segment = archive.segment(kind);
    let source = archive.uncompressed_segment_source(kind)?;
    if source.len() != segment.memory_size || !source.is_stable() {
        return Err(NsoLoadError::SourceRead(SourceReadError::SourceChanged));
    }

    let mut hasher = Sha256::new();
    let mut chunk = [0u8; NSO_LOAD_CHUNK_SIZE];
    let mut consumed = 0u64;
    while consumed < segment.memory_size {
        let amount = usize::try_from(
            (segment.memory_size - consumed).min(NSO_LOAD_CHUNK_SIZE as u64),
        ).map_err(|_| NsoLoadError::AddressOverflow)?;
        let bytes = &mut chunk[..amount];
        source.read_at(consumed, bytes).map_err(NsoLoadError::SourceRead)?;
        if segment.hash_checked {
            hasher.update(bytes);
        }
        let address = destination.checked_add(consumed)
            .ok_or(NsoLoadError::AddressOverflow)?;
        memory.initialize(address, bytes)?;
        consumed += amount as u64;
    }

    if !source.is_stable() {
        return Err(NsoLoadError::SourceRead(SourceReadError::SourceChanged));
    }
    if segment.hash_checked && hasher.finalize() != segment.sha256 {
        return Err(NsoLoadError::HashMismatch(kind));
    }
    Ok(())
}

fn map_and_populate_segment(
    memory: &mut GuestMemory,
    mapped_bases: &mut Vec<u64>,
    archive: &NsoArchive<'_>,
    module_base: u64,
    kind: NsoSegmentKind,
    additional_zero_size: u64,
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<Option<u64>, NsoLoadError> {
    let segment = archive.segment(kind);
    let address = module_base.checked_add(segment.memory_offset)
        .ok_or(NsoLoadError::AddressOverflow)?;

    if segment.memory_size == 0 {
        verify_empty_segment(archive, kind)?;
    }

    let mapped_extent = segment.memory_size.checked_add(additional_zero_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    if mapped_extent == 0 {
        return Ok(None);
    }

    map_region(
        memory,
        mapped_bases,
        address,
        mapped_extent,
        segment_permissions(kind, archive.header().execute_only_memory),
        segment.memory_size,
    )?;

    if segment.memory_size != 0 {
        if segment.compressed {
            // The LZ4 decoder allocates a full transient output buffer. Charge
            // that allocation before decoding, then release it after copying.
            let _temporary_reservation = memory_pools
                .map(|pools| pools.reserve_application_temporary(segment.memory_size))
                .transpose()?;
            let output = archive.decompress_lz4_segment(kind, segment.memory_size)?;
            memory.initialize(address, &output)?;
        } else {
            populate_uncompressed_segment(memory, address, archive, kind)?;
        }
    }
    // additional_zero_size is the NSO BSS tail and remains demand-zero in the
    // same page-aligned RW mapping as .data.
    Ok(Some(address))
}

fn load_nso_module_inner(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    mapped_bases: &mut Vec<u64>,
    mapped_before: u64,
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<LoadedNsoModule, NsoLoadError> {
    // Validate the complete virtual range before the first mapping. An image
    // that wraps or exceeds Horizon's user address space must leave no partial
    // segment mappings behind.
    let mut image_size = 0u64;
    for segment in &archive.header().segments {
        let segment_end = segment.memory_offset
            .checked_add(segment.memory_size)
            .ok_or(NsoLoadError::AddressOverflow)?;
        image_size = image_size.max(segment_end);
    }
    let data = archive.segment(NsoSegmentKind::Data);
    let bss_offset = data.memory_offset.checked_add(data.memory_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    let bss_size = archive.header().bss_size;
    let bss_end = bss_offset.checked_add(bss_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    image_size = image_size.max(bss_end);
    let image_end = module_base.checked_add(image_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    if image_end > crate::guest_memory::GUEST_VIRTUAL_ADDRESS_LIMIT {
        return Err(NsoLoadError::InvalidModuleLayout);
    }

    let text_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base,
        NsoSegmentKind::Text, 0, memory_pools,
    )?.ok_or(NsoLoadError::InvalidModuleLayout)?;

    let rodata_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base,
        NsoSegmentKind::Rodata, 0, memory_pools,
    )?;
    let data_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base,
        NsoSegmentKind::Data, bss_size, memory_pools,
    )?;

    let data = archive.segment(NsoSegmentKind::Data);
    let bss_offset = data.memory_offset.checked_add(data.memory_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    let bss_address = module_base.checked_add(bss_offset)
        .ok_or(NsoLoadError::AddressOverflow)?;

    let mapped_segment_count = 1
        + (if rodata_address.is_some() { 1 } else { 0 })
        + (if data_address.is_some() { 1 } else { 0 });

    Ok(LoadedNsoModule {
        module_base,
        image_size,
        text_address,
        rodata_address,
        data_address,
        bss_address: (bss_size != 0).then_some(bss_address),
        mapped_segment_count,
        mapped_bytes: memory.mapped_bytes().saturating_sub(mapped_before),
    })
}

/// Maps an NSO into an existing guest address space transactionally.
///
/// Text receives RX or X-only permissions, rodata receives R, and data/BSS
/// receive RW. Uncompressed segments stream in 64 KiB chunks. Compressed
/// segments use the bounded LZ4 decoder. On any failure, all mappings created
/// by this call are removed and pre-existing guest mappings remain untouched.
///
/// This maps a module image only. NPDM, MOD0, relocations, entry-point
/// discovery, TLS, process arguments, and Horizon process startup remain
/// separate work.
fn load_nso_module_transactional(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    memory_pools: Option<&GuestMemoryPools>,
    after_map: impl FnOnce(&LoadedNsoModule, &mut GuestMemory) -> Result<(), NsoLoadError>,
) -> Result<LoadedNsoModule, NsoLoadError> {
    let mut mapped_bases = Vec::new();
    mapped_bases.try_reserve_exact(4)
        .map_err(|_| NsoLoadError::AllocationFailure)?;
    let mapped_before = memory.mapped_bytes();

    let operation = (|| {
        let loaded = load_nso_module_inner(
            archive,
            memory,
            module_base,
            &mut mapped_bases,
            mapped_before,
            memory_pools,
        )?;
        after_map(&loaded, memory)?;
        Ok(loaded)
    })();

    match operation {
        Ok(loaded) => Ok(loaded),
        Err(error) => {
            for base in mapped_bases.into_iter().rev() {
                let _ = memory.unmap(base);
            }
            Err(error)
        }
    }
}

/// Maps an NSO image without applying dynamic relocations.
pub fn load_nso_module(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, NsoLoadError> {
    load_nso_module_transactional(archive, memory, module_base, None, |_, _| Ok(()))
}

/// Maps an NSO with all temporary compressed segment output charged to the
/// title's Application-pool ledger.
pub fn load_nso_module_with_memory_pools(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    memory_pools: &GuestMemoryPools,
) -> Result<LoadedNsoModule, NsoLoadError> {
    load_nso_module_transactional(
        archive,
        memory,
        module_base,
        Some(memory_pools),
        |_, _| Ok(()),
    )
}

/// Maps an NSO and applies supported AArch64 RELATIVE relocations in the same
/// rollback transaction. MOD0 is provided as a checked image-relative offset.
pub fn load_nso_module_with_mod0_relative_relocations(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    mod0_offset: u64,
) -> Result<(LoadedNsoModule, Mod0RelocationReport), NsoLoadError> {
    let mut report = None;
    let loaded = load_nso_module_transactional(
        archive,
        memory,
        module_base,
        None,
        |loaded, memory| {
            report = Some(apply_mod0_relative_relocations(
                archive,
                loaded,
                memory,
                mod0_offset,
            )?);
            Ok(())
        },
    )?;
    let report = report.ok_or(NsoLoadError::InvalidModuleLayout)?;
    Ok((loaded, report))
}


/// Pool-accounted authenticated-title path. Temporary compressed executable
/// output is charged to Application until it is copied into the guest pages.
pub fn load_nso_module_with_mod0_relative_relocations_and_memory_pools(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    mod0_offset: u64,
    memory_pools: &GuestMemoryPools,
) -> Result<(LoadedNsoModule, Mod0RelocationReport), NsoLoadError> {
    let mut report = None;
    let loaded = load_nso_module_transactional(
        archive,
        memory,
        module_base,
        Some(memory_pools),
        |loaded, memory| {
            report = Some(apply_mod0_relative_relocations(
                archive,
                loaded,
                memory,
                mod0_offset,
            )?);
            Ok(())
        },
    )?;
    let report = report.ok_or(NsoLoadError::InvalidModuleLayout)?;
    Ok((loaded, report))
}

/// Confirms the loader's bounded initialization contract and page assumptions.
pub fn abi_self_check() -> bool {
    NSO_LOAD_CHUNK_SIZE == 64 * 1024 && PAGE_SIZE == 4096
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        guest_memory::Permissions,
        guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        },
        package::SliceSource,
    };

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn mod0_relocation_fixture(relocation_type: u32, target_offset: u64, addend: i64) -> Vec<u8> {
        const TEXT_FILE: usize = 0x100;
        const TEXT_SIZE: usize = 0x80;
        const RODATA_FILE: usize = TEXT_FILE + TEXT_SIZE;
        const RODATA_SIZE: usize = 0x200;
        const DATA_FILE: usize = RODATA_FILE + RODATA_SIZE;
        const DATA_SIZE: usize = 0x400;
        const MOD0_OFFSET: usize = 0x20;
        const RELA_OFFSET: usize = 0x2080;

        let mut bytes = vec![0u8; DATA_FILE + DATA_SIZE];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, 0);
        put32(&mut bytes, 0x10, TEXT_FILE as u32);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, TEXT_SIZE as u32);
        put32(&mut bytes, 0x20, RODATA_FILE as u32);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, RODATA_SIZE as u32);
        put32(&mut bytes, 0x30, DATA_FILE as u32);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, DATA_SIZE as u32);
        put32(&mut bytes, 0x3c, 0x100);

        // MOD0 is explicitly supplied at image offset 0x20. Its offsets are
        // signed displacements relative to that header.
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET, u32::from_le_bytes(*b"MOD0"));
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 4, (0x2000i32 - MOD0_OFFSET as i32) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 8, (0x2400i32 - MOD0_OFFSET as i32) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 12, (0x2500i32 - MOD0_OFFSET as i32) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 16, (0x1100i32 - MOD0_OFFSET as i32) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 20, (0x1120i32 - MOD0_OFFSET as i32) as u32);
        put32(&mut bytes, TEXT_FILE + MOD0_OFFSET + 24, 0);

        let dynamic = DATA_FILE;
        put64(&mut bytes, dynamic, 7); // DT_RELA
        put64(&mut bytes, dynamic + 8, RELA_OFFSET as u64);
        put64(&mut bytes, dynamic + 16, 8); // DT_RELASZ
        put64(&mut bytes, dynamic + 24, 24);
        put64(&mut bytes, dynamic + 32, 9); // DT_RELAENT
        put64(&mut bytes, dynamic + 40, 24);
        put64(&mut bytes, dynamic + 48, 6); // DT_SYMTAB
        put64(&mut bytes, dynamic + 56, 0x1010);
        put64(&mut bytes, dynamic + 64, 11); // DT_SYMENT
        put64(&mut bytes, dynamic + 72, 24);
        put64(&mut bytes, dynamic + 80, 36); // DT_RELR
        put64(&mut bytes, dynamic + 88, 0x20a0);
        put64(&mut bytes, dynamic + 96, 35); // DT_RELRSZ
        put64(&mut bytes, dynamic + 104, 16);
        put64(&mut bytes, dynamic + 112, 37); // DT_RELRENT
        put64(&mut bytes, dynamic + 120, 8);
        put64(&mut bytes, dynamic + 128, 0); // DT_NULL
        put64(&mut bytes, dynamic + 136, 0);

        let rela_file = DATA_FILE + (RELA_OFFSET - 0x2000);
        put64(&mut bytes, rela_file, target_offset);
        put64(&mut bytes, rela_file + 8, u64::from(relocation_type));
        put64(&mut bytes, rela_file + 16, addend as u64);

        // DT_RELR direct offset followed by a one-bit bitmap. The implicit
        // addends at offsets 0x2110 and 0x2118 point into mapped .rodata.
        let relr_file = DATA_FILE + 0xa0;
        put64(&mut bytes, relr_file, 0x2110);
        put64(&mut bytes, relr_file + 8, 0b11);
        put64(&mut bytes, DATA_FILE + 0x100, 0xfeed_face_cafe_beef);
        put64(&mut bytes, DATA_FILE + 0x110, 0x1020);
        put64(&mut bytes, DATA_FILE + 0x118, 0x1030);
        bytes
    }




    fn mod0_relro_fixture_with_range(relro_start: u64, relro_end: u64) -> Vec<u8> {
        const DATA_FILE: usize = 0x100 + 0x80 + 0x200;
        const MOD0_FILE: usize = 0x100 + 0x20;
        const DATA_SIZE: usize = 0x3000;
        const MODULE_DATA_START: u64 = 0x2000;
        let mut bytes = mod0_relocation_fixture(1027, 0x3100, 0x1010);
        bytes.resize(DATA_FILE + DATA_SIZE, 0);

        // Expand the NSO data mapping to three pages; BSS follows it.
        put32(&mut bytes, 0x38, DATA_SIZE as u32);
        put32(
            &mut bytes,
            MOD0_FILE + 8,
            (0x5000i32 - 0x20i32) as u32,
        );
        put32(
            &mut bytes,
            MOD0_FILE + 12,
            (0x5100i32 - 0x20i32) as u32,
        );

        // LNY0/GOT and LNY1/RELRO offsets are signed relative to MOD0.
        put32(&mut bytes, MOD0_FILE + 0x1c, u32::from_le_bytes(*b"LNY0"));
        put32(
            &mut bytes,
            MOD0_FILE + 0x20,
            ((0x2100i32 - 0x20i32) as u32),
        );
        put32(
            &mut bytes,
            MOD0_FILE + 0x24,
            ((0x2120i32 - 0x20i32) as u32),
        );
        put32(&mut bytes, MOD0_FILE + 0x28, u32::from_le_bytes(*b"LNY1"));
        put32(
            &mut bytes,
            MOD0_FILE + 0x2c,
            (i32::try_from(relro_start).unwrap() - 0x20) as u32,
        );
        put32(
            &mut bytes,
            MOD0_FILE + 0x30,
            (i32::try_from(relro_end).unwrap() - 0x20) as u32,
        );
        put32(&mut bytes, MOD0_FILE + 0x34, u32::from_le_bytes(*b"LNY2"));
        put32(&mut bytes, MOD0_FILE + 0x38, 1);
        put32(&mut bytes, MOD0_FILE + 0x3c, 0);

        // Keep the base-relative displacement explicit in this fixture.
        assert_eq!(MODULE_DATA_START, 0x2000);
        bytes
    }

    fn mod0_relro_fixture() -> Vec<u8> {
        mod0_relro_fixture_with_range(0x3000, 0x4000)
    }

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x10c];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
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
        put32(&mut bytes, 0x0c, 0x38);
        bytes[0x100..0x104].copy_from_slice(b"TEXT");
        bytes[0x104..0x108].copy_from_slice(b"RODT");
        bytes[0x108..0x10c].copy_from_slice(b"DATA");
        for index in 0..3 {
            let start = 0x100 + index * 4;
            let digest = crate::sha256::digest(&bytes[start..start + 4]);
            let hash_offset = 0xa0 + index * 0x20;
            bytes[hash_offset..hash_offset + 0x20].copy_from_slice(&digest);
        }
        bytes
    }

    fn compressed_text_fixture() -> Vec<u8> {
        let block = [0x40, b'T', b'E', b'X', b'T'];
        let mut bytes = vec![0u8; 0x100 + block.len()];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, 0x09); // text compressed + text SHA-256
        put32(&mut bytes, 0x10, 0x100);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, 4);
        let empty_offset = bytes.len() as u32;
        put32(&mut bytes, 0x20, empty_offset);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, 0);
        put32(&mut bytes, 0x30, empty_offset);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, 0);
        put32(&mut bytes, 0x60, block.len() as u32);
        bytes[0x100..].copy_from_slice(&block);
        bytes[0xa0..0xc0].copy_from_slice(&crate::sha256::digest(b"TEXT"));
        bytes
    }

    #[test]
    fn maps_segments_with_wx_permissions_and_zero_filled_bss() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        let base = 0x0100_0000;
        let loaded = load_nso_module(&archive, &mut memory, base).unwrap();

        assert_eq!(loaded.module_base, base);
        assert_eq!(loaded.image_size, 0x2084);
        assert_eq!(loaded.text_address, base);
        assert_eq!(loaded.rodata_address, Some(base + 0x1000));
        assert_eq!(loaded.data_address, Some(base + 0x2000));
        assert_eq!(loaded.bss_address, Some(base + 0x2004));
        assert_eq!(loaded.mapped_segment_count, 3);
        assert_eq!(loaded.mapped_bytes, (PAGE_SIZE * 3) as u64);
        assert_eq!(memory.region_count(), 3);
        assert_eq!(memory.mapped_bytes(), (PAGE_SIZE * 3) as u64);

        let mut text = [0u8; 4];
        memory.read(loaded.text_address, &mut text).unwrap();
        assert_eq!(&text, b"TEXT");
        assert_eq!(memory.fetch_u32(loaded.text_address).unwrap(), u32::from_le_bytes(*b"TEXT"));
        assert_eq!(
            memory.write(loaded.text_address, b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );

        let mut rodata = [0u8; 4];
        memory.read(loaded.rodata_address.unwrap(), &mut rodata).unwrap();
        assert_eq!(&rodata, b"RODT");
        assert_eq!(
            memory.write(loaded.rodata_address.unwrap(), b"FAIL"),
            Err(MemoryError::PermissionDenied)
        );

        memory.write(loaded.data_address.unwrap(), b"EDIT").unwrap();
        let mut data = [0u8; 4];
        memory.read(loaded.data_address.unwrap(), &mut data).unwrap();
        assert_eq!(&data, b"EDIT");

        let mut bss = [0xff; 0x80];
        memory.read(loaded.bss_address.unwrap(), &mut bss).unwrap();
        assert!(bss.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn maps_execute_only_text_without_guest_read_permission() {
        let mut bytes = fixture();
        put32(&mut bytes, 0x0c, 0x78); // hashes + execute-only
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        let loaded = load_nso_module(&archive, &mut memory, 0x0100_0000).unwrap();

        let mut output = [0u8; 4];
        assert_eq!(
            memory.read(loaded.text_address, &mut output),
            Err(MemoryError::PermissionDenied)
        );
        assert_eq!(memory.fetch_u32(loaded.text_address).unwrap(), u32::from_le_bytes(*b"TEXT"));
    }

    #[test]
    fn loads_lz4_compressed_text_and_verifies_its_hash_before_mapping() {
        let bytes = compressed_text_fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        let loaded = load_nso_module(&archive, &mut memory, 0x0200_0000).unwrap();

        let mut text = [0u8; 4];
        memory.read(loaded.text_address, &mut text).unwrap();
        assert_eq!(&text, b"TEXT");
        assert_eq!(loaded.rodata_address, None);
        assert_eq!(loaded.data_address, None);
        assert_eq!(loaded.bss_address, None);
    }

    #[test]
    fn pool_aware_compressed_loader_releases_temporary_output_after_mapping() {
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let bytes = compressed_text_fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new_with_pools(1024 * 1024, pools.clone()).unwrap();

        let loaded = load_nso_module_with_memory_pools(
            &archive,
            &mut memory,
            0x0240_0000,
            &pools,
        ).unwrap();

        assert_eq!(memory.committed_bytes(), PAGE_SIZE as u64);
        assert_eq!(
            pools.snapshot().application_gameplay_used_bytes,
            memory.committed_bytes(),
            "temporary decompression output must be released after copying",
        );
        let mut text = [0u8; 4];
        memory.read(loaded.text_address, &mut text).unwrap();
        assert_eq!(&text, b"TEXT");
        drop(memory);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn pool_aware_compressed_loader_rolls_back_when_temporary_output_is_exhausted() {
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let blocker = pools.reserve_application_temporary(
            pools.plan().application_gameplay_bytes,
        ).unwrap();
        let bytes = compressed_text_fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new_with_pools(1024 * 1024, pools.clone()).unwrap();

        assert_eq!(
            load_nso_module_with_memory_pools(
                &archive,
                &mut memory,
                0x0240_0000,
                &pools,
            ),
            Err(NsoLoadError::MemoryPool(GuestMemoryPoolError::PoolExhausted)),
        );
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
        drop(blocker);
        assert_eq!(pools.snapshot().application_gameplay_used_bytes, 0);
    }

    #[test]
    fn rolls_back_compressed_mapping_when_decompressed_hash_fails() {
        let mut bytes = compressed_text_fixture();
        bytes[0xa0] ^= 0xff;
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module(&archive, &mut memory, 0x0250_0000),
            Err(NsoLoadError::Archive(NsoError::HashMismatch(
                NsoSegmentKind::Text
            )))
        );
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn rejects_module_base_overflow_without_creating_mappings() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module(&archive, &mut memory, u64::MAX - (PAGE_SIZE as u64 - 1)),
            Err(NsoLoadError::AddressOverflow)
        );
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
    }

    #[test]
    fn rolls_back_all_new_mappings_when_uncompressed_hash_fails() {
        let mut bytes = fixture();
        bytes[0x108] ^= 0xff;
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_nso_module(&archive, &mut memory, 0x0300_0000),
            Err(NsoLoadError::HashMismatch(NsoSegmentKind::Data))
        );
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn rolls_back_prior_segments_when_guest_mapping_overlaps_existing_region() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory
            .map(0x0400_1000, 4, Permissions::READ, Some(b"KEEP"))
            .unwrap();

        assert_eq!(
            load_nso_module(&archive, &mut memory, 0x0400_0000),
            Err(NsoLoadError::Memory(MemoryError::OverlappingMapping))
        );
        assert_eq!(memory.region_count(), 1);
        let mut existing = [0u8; 4];
        memory.read(0x0400_1000, &mut existing).unwrap();
        assert_eq!(&existing, b"KEEP");
    }

    #[test]
    fn applies_relative_mod0_relocation_after_transactional_nso_mapping() {
        let bytes = mod0_relocation_fixture(1027, 0x2100, 0x1010);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        memory.map(0x0900_0000, 4, Permissions::READ, Some(b"KEEP")).unwrap();

        let (loaded, report) = load_nso_module_with_mod0_relative_relocations(
            &archive,
            &mut memory,
            0x0600_0000,
            0x20,
        ).unwrap();

        assert_eq!(loaded.image_size, 0x2500);
        assert_eq!(report.relative_applied, 1);
        assert_eq!(report.relr_applied, 2);
        assert_eq!(report.no_op_entries, 0);
        assert_eq!(memory.read_u64(0x0600_2100).unwrap(), 0x0600_1010);
        assert_eq!(memory.read_u64(0x0600_2110).unwrap(), 0x0600_1020);
        assert_eq!(memory.read_u64(0x0600_2118).unwrap(), 0x0600_1030);
        let mut preserved = [0u8; 4];
        memory.read(0x0900_0000, &mut preserved).unwrap();
        assert_eq!(&preserved, b"KEEP");
    }

    #[test]
    fn mod0_relro_becomes_read_only_and_locked_after_relative_relocations() {
        let bytes = mod0_relro_fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        let base = 0x0650_0000;

        let (loaded, report) = load_nso_module_with_mod0_relative_relocations(
            &archive, &mut memory, base, 0x20,
        ).unwrap();

        assert_eq!(loaded.image_size, 0x5100);
        assert_eq!(report.relative_applied, 1);
        assert_eq!(report.relr_applied, 2);
        // RELA wrote a value into the RELRO page before the loader sealed it.
        assert_eq!(memory.read_u64(base + 0x3100).unwrap(), base + 0x1010);
        assert_eq!(
            memory.write_u64(base + 0x3100, 0xdead_beef),
            Err(MemoryError::PermissionDenied)
        );
        assert_eq!(
            memory.protect(base + 0x3000, PAGE_SIZE, Permissions::READ_WRITE),
            Err(MemoryError::PermissionLocked)
        );

        // The adjacent data page is still writable.
        memory.write_u64(base + 0x4000, 0x1234_5678).unwrap();
        assert_eq!(memory.read_u64(base + 0x4000).unwrap(), 0x1234_5678);
    }

    #[test]
    fn malformed_or_unaligned_relro_rolls_back_all_nso_mappings() {
        let cases = [
            (0x3008, 0x4000, Mod0Error::UnalignedRelroRange),
            (0x1000, 0x2000, Mod0Error::InvalidRelroRange),
        ];
        for (start, end, expected) in cases {
            let bytes = mod0_relro_fixture_with_range(start, end);
            let source = SliceSource::new(&bytes);
            let archive = NsoArchive::parse(&source).unwrap();
            let mut memory = GuestMemory::new(1024 * 1024).unwrap();
            assert_eq!(
                load_nso_module_with_mod0_relative_relocations(
                    &archive, &mut memory, 0x0660_0000, 0x20
                ).err(),
                Some(NsoLoadError::Mod0(expected))
            );
            assert!(memory.is_empty());
            assert_eq!(memory.mapped_bytes(), 0);
            assert_eq!(memory.committed_bytes(), 0);
        }
    }

    #[test]
    fn mod0_relative_relocation_skips_r_aarch64_none_records() {
        let bytes = mod0_relocation_fixture(0, 0, 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        let (_, report) = load_nso_module_with_mod0_relative_relocations(
            &archive, &mut memory, 0x0608_0000, 0x20
        ).unwrap();
        assert_eq!(report.relative_applied, 0);
        assert_eq!(report.relr_applied, 2);
        assert_eq!(report.no_op_entries, 1);
    }

    #[test]
    fn mod0_relocation_rejects_read_only_targets_and_rolls_back_mappings() {
        let bytes = mod0_relocation_fixture(1027, 0x1000, 0x1010);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relative_relocations(
                &archive, &mut memory, 0x0610_0000, 0x20
            ),
            Err(NsoLoadError::Mod0(Mod0Error::RelocationTargetOutsideWritableData))
        ));
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn mod0_relocation_rejects_symbol_based_and_unknown_relocation_types() {
        let bytes = mod0_relocation_fixture(1025, 0x2100, 0x1010);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relative_relocations(
                &archive, &mut memory, 0x0620_0000, 0x20
            ),
            Err(NsoLoadError::Mod0(Mod0Error::UnsupportedRelocationType(1025)))
        ));
        assert!(memory.is_empty());
    }

    #[test]
    fn mod0_relocation_rejects_out_of_image_values_and_bad_mod0_offsets() {
        let bytes = mod0_relocation_fixture(1027, 0x2100, i64::MAX);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();
        assert!(matches!(
            load_nso_module_with_mod0_relative_relocations(
                &archive, &mut memory, 0x0630_0000, 0x20
            ),
            Err(NsoLoadError::Mod0(Mod0Error::RelocationValueOutOfImage))
        ));
        assert!(memory.is_empty());

        assert!(matches!(
            load_nso_module_with_mod0_relative_relocations(
                &archive, &mut memory, 0x0640_0000, 0x2500
            ),
            Err(NsoLoadError::Mod0(Mod0Error::InvalidImageRange))
        ));
        assert!(memory.is_empty());
    }

    #[test]
    fn backing_budget_failure_rolls_back_prior_segment_pages() {
        let bytes = fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        // Keep address-space capacity above the three page-aligned NSO
        // segments so this test isolates backing-page exhaustion only.
        let mut memory = GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap();
        memory.set_backing_budget_limit(PAGE_SIZE as u64);

        assert_eq!(
            load_nso_module(&archive, &mut memory, 0x0500_0000),
            Err(NsoLoadError::Memory(MemoryError::BackingBudgetExceeded))
        );
        assert!(memory.is_empty());
        assert_eq!(memory.committed_bytes(), 0);
        assert_eq!(memory.mapped_bytes(), 0);
    }
}
