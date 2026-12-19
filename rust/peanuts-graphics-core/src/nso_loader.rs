//! Transactional NSO0 module mapping into Rust-owned guest memory.
//!
//! Uncompressed segments stream into sparse guest pages with SHA-256 checks.
//! Compressed segments use the bounded LZ4 decoder. Failed loads roll back all
//! mappings created by the current operation.

use crate::guest_memory::{GuestMemory, MemoryError, Permissions, PAGE_SIZE};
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
    InvalidModuleLayout,
    HashMismatch(NsoSegmentKind),
}

impl From<NsoError> for NsoLoadError {
    fn from(value: NsoError) -> Self { Self::Archive(value) }
}

impl From<MemoryError> for NsoLoadError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedNsoModule {
    pub module_base: u64,
    pub text_address: u64,
    pub rodata_address: Option<u64>,
    pub data_address: Option<u64>,
    pub bss_address: Option<u64>,
    pub mapped_segment_count: usize,
    pub mapped_bytes: u64,
}

fn backing_bytes_for_region(size: u64) -> Result<u64, NsoLoadError> {
    let page_size = PAGE_SIZE as u64;
    let pages = size / page_size + u64::from(size % page_size != 0);
    pages.checked_mul(page_size)
        .ok_or(NsoLoadError::Memory(MemoryError::BackingBudgetExceeded))
}

fn check_region_budget(
    memory: &GuestMemory,
    size: u64,
    initialize_bytes: bool,
) -> Result<(), NsoLoadError> {
    let mapped_after = memory.mapped_bytes().checked_add(size)
        .ok_or(NsoLoadError::Memory(MemoryError::BudgetExceeded))?;
    if mapped_after > memory.budget_bytes() {
        return Err(NsoLoadError::Memory(MemoryError::BudgetExceeded));
    }

    if initialize_bytes {
        let required = backing_bytes_for_region(size)?;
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
    initialize_bytes: bool,
) -> Result<(), NsoLoadError> {
    if size == 0 { return Ok(()); }
    check_region_budget(memory, size, initialize_bytes)?;
    let host_size = usize::try_from(size).map_err(|_| NsoLoadError::AddressOverflow)?;
    memory.map(base, host_size, permissions, None)?;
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
) -> Result<Option<u64>, NsoLoadError> {
    let segment = archive.segment(kind);
    let address = module_base.checked_add(segment.memory_offset)
        .ok_or(NsoLoadError::AddressOverflow)?;

    if segment.memory_size == 0 {
        verify_empty_segment(archive, kind)?;
        return Ok(None);
    }

    map_region(
        memory,
        mapped_bases,
        address,
        segment.memory_size,
        segment_permissions(kind, archive.header().execute_only_memory),
        true,
    )?;

    if segment.compressed {
        let output = archive.decompress_lz4_segment(kind, segment.memory_size)?;
        memory.initialize(address, &output)?;
    } else {
        populate_uncompressed_segment(memory, address, archive, kind)?;
    }
    Ok(Some(address))
}

fn load_nso_module_inner(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
    mapped_bases: &mut Vec<u64>,
    mapped_before: u64,
) -> Result<LoadedNsoModule, NsoLoadError> {
    let text_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base, NsoSegmentKind::Text,
    )?.ok_or(NsoLoadError::InvalidModuleLayout)?;

    let rodata_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base, NsoSegmentKind::Rodata,
    )?;
    let data_address = map_and_populate_segment(
        memory, mapped_bases, archive, module_base, NsoSegmentKind::Data,
    )?;

    let data = archive.segment(NsoSegmentKind::Data);
    let bss_offset = data.memory_offset.checked_add(data.memory_size)
        .ok_or(NsoLoadError::AddressOverflow)?;
    let bss_address = module_base.checked_add(bss_offset)
        .ok_or(NsoLoadError::AddressOverflow)?;
    let bss_size = archive.header().bss_size;
    if bss_size != 0 {
        map_region(
            memory,
            mapped_bases,
            bss_address,
            bss_size,
            Permissions::READ_WRITE,
            false,
        )?;
    }

    let mapped_segment_count = 1
        + usize::from(rodata_address.is_some())
        + usize::from(data_address.is_some());
    Ok(LoadedNsoModule {
        module_base,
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
pub fn load_nso_module(
    archive: &NsoArchive<'_>,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, NsoLoadError> {
    let mut mapped_bases = Vec::new();
    mapped_bases.try_reserve_exact(4)
        .map_err(|_| NsoLoadError::AllocationFailure)?;
    let mapped_before = memory.mapped_bytes();

    match load_nso_module_inner(archive, memory, module_base, &mut mapped_bases, mapped_before) {
        Ok(loaded) => Ok(loaded),
        Err(error) => {
            for base in mapped_bases.into_iter().rev() {
                let _ = memory.unmap(base);
            }
            Err(error)
        }
    }
}
