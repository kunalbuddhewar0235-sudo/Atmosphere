//! Bounded parser for the Switch MOD0 module header and ELF64 dynamic metadata.
//!
//! This module inspects a module that has already been mapped by the Rust NSO
//! loader. It validates MOD0's relative ranges, bounds the dynamic table,
//! extracts RELA/string/symbol metadata, and applies only bounded relative
//! RELA/RELR relocations into explicitly writable data/BSS ranges. Symbol-based
//! relocations still require a module symbol resolver, and this module does not
//! choose the program entry point or start a Horizon process.

use crate::guest_memory::{GuestMemory, MemoryError};

pub const MOD0_HEADER_SIZE: usize = 0x1c;
pub const MOD0_DYNAMIC_ENTRY_SIZE: usize = 0x10;
pub const MOD0_RELA_ENTRY_SIZE: usize = 0x18;
pub const MOD0_RELR_ENTRY_SIZE: usize = 8;
pub const MOD0_MAX_RELOCATION_ENTRIES: usize = 1_000_000;
pub const MOD0_MAX_DYNAMIC_ENTRIES: usize = 4096;
pub const MOD0_MAX_NEEDED_ENTRIES: usize = 256;
pub const MOD0_MAX_NEEDED_NAME_BYTES: usize = 256;

const MOD0_MAGIC: u32 = u32::from_le_bytes(*b"MOD0");
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_STRSZ: i64 = 10;
const DT_SYMENT: i64 = 11;
const DT_RELRSZ: i64 = 35;
const DT_RELR: i64 = 36;
const DT_RELRENT: i64 = 37;

pub const R_AARCH64_ABS64: u32 = 257;
pub const R_AARCH64_GLOB_DAT: u32 = 1025;
pub const R_AARCH64_JUMP_SLOT: u32 = 1026;
pub const R_AARCH64_RELATIVE: u32 = 1027;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mod0Error {
    Memory(MemoryError),
    InvalidImageRange,
    InvalidMod0Alignment,
    InvalidMagic,
    DynamicTableOutOfBounds,
    DynamicTableUnterminated,
    DuplicateDynamicTag(i64),
    IncompleteRelaMetadata,
    InvalidRelaEntrySize,
    InvalidRelaTable,
    IncompleteRelrMetadata,
    InvalidRelrEntrySize,
    InvalidRelrTable,
    TooManyRelocations,
    MissingStringTable,
    InvalidStringTable,
    NeededStringOutOfBounds,
    NeededStringUnterminated,
    TooManyNeededEntries,
    InvalidDynamicPointer(i64),
    UnsupportedRelocationType(u32),
    SymbolRelocationRequiresResolver(u32),
    InvalidRelocationTarget,
    RelocationTargetNotWritable,
    DuplicateRelocationTarget,
    RelocationValueOutsideImage,
    RelativeRelocationHasSymbol,
    RelocationIndexOutOfRange,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mod0Header {
    pub mod0_offset: u64,
    pub dynamic_offset: i32,
    pub bss_start_offset: i32,
    pub bss_end_offset: i32,
    pub eh_frame_header_start_offset: i32,
    pub eh_frame_header_end_offset: i32,
    pub module_object_start_offset: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mod0Range {
    pub start: u64,
    pub end: u64,
}

impl Mod0Range {
    pub fn size(self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mod0RelocationTable {
    pub offset: u64,
    pub size: u64,
    pub entry_size: u64,
}

impl Mod0RelocationTable {
    pub fn entry_count(self) -> u64 {
        if self.entry_size == 0 { 0 } else { self.size / self.entry_size }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mod0DynamicMetadata {
    pub dynamic_table_offset: u64,
    pub dynamic_entry_count: usize,
    pub relocation_table: Option<Mod0RelocationTable>,
    pub relr_table: Option<Mod0RelocationTable>,
    /// Expanded image-relative target offsets decoded from the packed RELR table.
    pub relr_target_offsets: Vec<u64>,
    pub string_table_offset: Option<u64>,
    pub string_table_size: Option<u64>,
    pub symbol_table_offset: Option<u64>,
    pub symbol_entry_size: Option<u64>,
    pub needed_string_offsets: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mod0ImageMetadata {
    pub header: Mod0Header,
    pub bss: Mod0Range,
    pub eh_frame_header: Mod0Range,
    /// Image-relative module-object slot. None means the MOD0 field was zero. 
    pub module_object_offset: Option<u64>,
    pub dynamic: Mod0DynamicMetadata,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mod0Rela {
    pub offset: u64,
    pub symbol_index: u32,
    pub relocation_type: u32,
    pub addend: i64,
}

fn read_u32(memory: &GuestMemory, address: u64) -> Result<u32, Mod0Error> {
    let mut bytes = [0u8; 4];
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_i32(memory: &GuestMemory, address: u64) -> Result<i32, Mod0Error> {
    let mut bytes = [0u8; 4];
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
    Ok(i32::from_le_bytes(bytes))
}

fn read_u64(memory: &GuestMemory, address: u64) -> Result<u64, Mod0Error> {
    let mut bytes = [0u8; 8];
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_i64(memory: &GuestMemory, address: u64) -> Result<i64, Mod0Error> {
    let mut bytes = [0u8; 8];
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
    Ok(i64::from_le_bytes(bytes))
}

/// Adds a signed MOD0-relative displacement to the MOD0 image offset.
fn add_signed_relative(base: u64, relative: i32) -> Result<u64, Mod0Error> {
    if relative >= 0 {
        base.checked_add(relative as u64)
            .ok_or(Mod0Error::InvalidImageRange)
    } else {
        base.checked_sub(u64::from(relative.unsigned_abs()))
            .ok_or(Mod0Error::InvalidImageRange)
    }
}

fn validate_range(start: u64, size: u64, image_size: u64) -> Result<Mod0Range, Mod0Error> {
    let end = start.checked_add(size).ok_or(Mod0Error::InvalidImageRange)?;
    if start > image_size || end > image_size {
        return Err(Mod0Error::InvalidImageRange);
    }
    Ok(Mod0Range { start, end })
}

fn relative_range(
    mod0_offset: u64,
    start_offset: i32,
    end_offset: i32,
    image_size: u64,
) -> Result<Mod0Range, Mod0Error> {
    if start_offset == 0 && end_offset == 0 {
        return Ok(Mod0Range::default());
    }
    let start = add_signed_relative(mod0_offset, start_offset)?;
    let end = add_signed_relative(mod0_offset, end_offset)?;
    let size = end.checked_sub(start).ok_or(Mod0Error::InvalidImageRange)?;
    validate_range(start, size, image_size)
}

fn read_mod0_header(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    mod0_offset: u64,
) -> Result<Mod0Header, Mod0Error> {
    if mod0_offset & 3 != 0 {
        return Err(Mod0Error::InvalidMod0Alignment);
    }
    let header_end = mod0_offset.checked_add(MOD0_HEADER_SIZE as u64)
        .ok_or(Mod0Error::InvalidImageRange)?;
    if header_end > image_size {
        return Err(Mod0Error::InvalidImageRange);
    }

    let header_address = module_base.checked_add(mod0_offset)
        .ok_or(Mod0Error::InvalidImageRange)?;
    if read_u32(memory, header_address)? != MOD0_MAGIC {
        return Err(Mod0Error::InvalidMagic);
    }

    Ok(Mod0Header {
        mod0_offset,
        dynamic_offset: read_i32(memory, header_address + 4)?,
        bss_start_offset: read_i32(memory, header_address + 8)?,
        bss_end_offset: read_i32(memory, header_address + 12)?,
        eh_frame_header_start_offset: read_i32(memory, header_address + 16)?,
        eh_frame_header_end_offset: read_i32(memory, header_address + 20)?,
        module_object_start_offset: read_i32(memory, header_address + 24)?,
    })
}

fn set_unique(target: &mut Option<u64>, value: u64, tag: i64) -> Result<(), Mod0Error> {
    if target.replace(value).is_some() {
        return Err(Mod0Error::DuplicateDynamicTag(tag));
    }
    Ok(())
}

fn parse_dynamic(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    header: Mod0Header,
) -> Result<Mod0DynamicMetadata, Mod0Error> {
    let dynamic_table_offset = add_signed_relative(header.mod0_offset, header.dynamic_offset)
        .map_err(|_| Mod0Error::DynamicTableOutOfBounds)?;
    let header_end = header.mod0_offset
        .checked_add(MOD0_HEADER_SIZE as u64)
        .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
    if header.dynamic_offset == 0
        || dynamic_table_offset & 7 != 0
        || dynamic_table_offset < header_end
        || dynamic_table_offset >= image_size
    {
        return Err(Mod0Error::DynamicTableOutOfBounds);
    }

    let mut metadata = Mod0DynamicMetadata {
        dynamic_table_offset,
        ..Mod0DynamicMetadata::default()
    };
    let mut rela_offset = None;
    let mut rela_size = None;
    let mut rela_entry_size = None;
    let mut relr_offset = None;
    let mut relr_size = None;
    let mut relr_entry_size = None;
    let mut strtab_offset = None;
    let mut strtab_size = None;
    let mut symtab_offset = None;
    let mut sym_entry_size = None;

    for index in 0..MOD0_MAX_DYNAMIC_ENTRIES {
        let entry_offset = (index as u64)
            .checked_mul(MOD0_DYNAMIC_ENTRY_SIZE as u64)
            .and_then(|value| dynamic_table_offset.checked_add(value))
            .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
        let entry_end = entry_offset.checked_add(MOD0_DYNAMIC_ENTRY_SIZE as u64)
            .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
        if entry_end > image_size {
            return Err(Mod0Error::DynamicTableOutOfBounds);
        }
        let address = module_base.checked_add(entry_offset)
            .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
        let tag = read_i64(memory, address)?;
        let value = read_u64(memory, address + 8)?;

        if tag == DT_NULL {
            metadata.dynamic_entry_count = index + 1;
            return finish_dynamic(
                memory, module_base, image_size, metadata,
                rela_offset, rela_size, rela_entry_size,
                relr_offset, relr_size, relr_entry_size,
                strtab_offset, strtab_size, symtab_offset, sym_entry_size,
            );
        }

        match tag {
            DT_NEEDED => {
                if metadata.needed_string_offsets.len() >= MOD0_MAX_NEEDED_ENTRIES {
                    return Err(Mod0Error::TooManyNeededEntries);
                }
                let offset = u32::try_from(value)
                    .map_err(|_| Mod0Error::NeededStringOutOfBounds)?;
                metadata.needed_string_offsets.push(offset);
            }
            DT_RELA => set_unique(&mut rela_offset, value, tag)?,
            DT_RELASZ => set_unique(&mut rela_size, value, tag)?,
            DT_RELAENT => set_unique(&mut rela_entry_size, value, tag)?,
            DT_RELR => set_unique(&mut relr_offset, value, tag)?,
            DT_RELRSZ => set_unique(&mut relr_size, value, tag)?,
            DT_RELRENT => set_unique(&mut relr_entry_size, value, tag)?,
            DT_STRTAB => set_unique(&mut strtab_offset, value, tag)?,
            DT_STRSZ => set_unique(&mut strtab_size, value, tag)?,
            DT_SYMTAB => set_unique(&mut symtab_offset, value, tag)?,
            DT_SYMENT => set_unique(&mut sym_entry_size, value, tag)?,
            _ => {}
        }
    }

    Err(Mod0Error::DynamicTableUnterminated)
}

#[allow(clippy::too_many_arguments)]
fn decode_relr_targets(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    table_offset: u64,
    table_size: u64,
) -> Result<Vec<u64>, Mod0Error> {
    if table_offset & 7 != 0 || table_size % MOD0_RELR_ENTRY_SIZE as u64 != 0 {
        return Err(Mod0Error::InvalidRelrTable);
    }
    validate_range(table_offset, table_size, image_size)
        .map_err(|_| Mod0Error::InvalidRelrTable)?;
    let word_count = table_size / MOD0_RELR_ENTRY_SIZE as u64;
    if word_count > MOD0_MAX_RELOCATION_ENTRIES as u64 {
        return Err(Mod0Error::TooManyRelocations);
    }

    let mut targets = Vec::new();
    let reserve = usize::try_from(word_count).map_err(|_| Mod0Error::TooManyRelocations)?;
    targets.try_reserve_exact(reserve).map_err(|_| Mod0Error::TooManyRelocations)?;

    let mut next_cursor: Option<u64> = None;
    for index in 0..word_count {
        let word_offset = index.checked_mul(MOD0_RELR_ENTRY_SIZE as u64)
            .and_then(|value| table_offset.checked_add(value))
            .ok_or(Mod0Error::InvalidRelrTable)?;
        let address = module_base.checked_add(word_offset)
            .ok_or(Mod0Error::InvalidRelrTable)?;
        let word = read_u64(memory, address)?;

        if word & 1 == 0 {
            let target = word;
            if target & 7 != 0
                || next_cursor.is_some_and(|cursor| target < cursor)
                || target.checked_add(8).filter(|end| *end <= image_size).is_none()
            {
                return Err(Mod0Error::InvalidRelrTable);
            }
            if targets.len() >= MOD0_MAX_RELOCATION_ENTRIES {
                return Err(Mod0Error::TooManyRelocations);
            }
            targets.try_reserve(1).map_err(|_| Mod0Error::TooManyRelocations)?;
            targets.push(target);
            next_cursor = Some(target.checked_add(8).ok_or(Mod0Error::InvalidRelrTable)?);
        } else {
            let cursor = next_cursor.ok_or(Mod0Error::InvalidRelrTable)?;
            let bitmap = word >> 1;
            for bit in 0..63u32 {
                if (bitmap & (1u64 << bit)) == 0 {
                    continue;
                }
                let target = cursor
                    .checked_add(u64::from(bit) * 8)
                    .ok_or(Mod0Error::InvalidRelrTable)?;
                if target & 7 != 0
                    || target.checked_add(8).filter(|end| *end <= image_size).is_none()
                {
                    return Err(Mod0Error::InvalidRelrTable);
                }
                if targets.len() >= MOD0_MAX_RELOCATION_ENTRIES {
                    return Err(Mod0Error::TooManyRelocations);
                }
                targets.try_reserve(1).map_err(|_| Mod0Error::TooManyRelocations)?;
                targets.push(target);
            }
            next_cursor = Some(
                cursor.checked_add(63 * 8).ok_or(Mod0Error::InvalidRelrTable)?
            );
            if next_cursor.is_some_and(|next| next > image_size) {
                return Err(Mod0Error::InvalidRelrTable);
            }
        }
    }
    Ok(targets)
}

fn finish_dynamic(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    mut metadata: Mod0DynamicMetadata,
    rela_offset: Option<u64>,
    rela_size: Option<u64>,
    rela_entry_size: Option<u64>,
    relr_offset: Option<u64>,
    relr_size: Option<u64>,
    relr_entry_size: Option<u64>,
    strtab_offset: Option<u64>,
    strtab_size: Option<u64>,
    symtab_offset: Option<u64>,
    sym_entry_size: Option<u64>,
) -> Result<Mod0DynamicMetadata, Mod0Error> {
    match (rela_offset, rela_size, rela_entry_size) {
        (None, None, None) => {}
        (Some(offset), Some(size), Some(entry_size)) => {
            if entry_size != MOD0_RELA_ENTRY_SIZE as u64 {
                return Err(Mod0Error::InvalidRelaEntrySize);
            }
            if size % entry_size != 0 {
                return Err(Mod0Error::InvalidRelaTable);
            }
            if size / entry_size > MOD0_MAX_RELOCATION_ENTRIES as u64 {
                return Err(Mod0Error::TooManyRelocations);
            }
            validate_range(offset, size, image_size)
                .map_err(|_| Mod0Error::InvalidRelaTable)?;
            if size != 0 && offset & 7 != 0 {
                return Err(Mod0Error::InvalidRelaTable);
            }
            metadata.relocation_table = Some(Mod0RelocationTable {
                offset, size, entry_size,
            });
        }
        _ => return Err(Mod0Error::IncompleteRelaMetadata),
    }

    match (relr_offset, relr_size, relr_entry_size) {
        (None, None, None) => {}
        (Some(offset), Some(size), Some(entry_size)) => {
            if entry_size != MOD0_RELR_ENTRY_SIZE as u64 {
                return Err(Mod0Error::InvalidRelrEntrySize);
            }
            if size % entry_size != 0 {
                return Err(Mod0Error::InvalidRelrTable);
            }
            metadata.relr_target_offsets =
                decode_relr_targets(memory, module_base, image_size, offset, size)?;
            metadata.relr_table = Some(Mod0RelocationTable { offset, size, entry_size });
        }
        _ => return Err(Mod0Error::IncompleteRelrMetadata),
    }

    match (strtab_offset, strtab_size) {
        (None, None) if metadata.needed_string_offsets.is_empty() => {}
        (Some(offset), Some(size)) if size != 0 => {
            validate_range(offset, size, image_size)
                .map_err(|_| Mod0Error::InvalidStringTable)?;
            metadata.string_table_offset = Some(offset);
            metadata.string_table_size = Some(size);
        }
        _ => return Err(Mod0Error::MissingStringTable),
    }

    match (symtab_offset, sym_entry_size) {
        (None, None) => {}
        (Some(offset), Some(entry_size)) => {
            if entry_size != 24 {
                return Err(Mod0Error::InvalidDynamicPointer(DT_SYMENT));
            }
            if offset >= image_size || offset & 7 != 0 {
                return Err(Mod0Error::InvalidDynamicPointer(DT_SYMTAB));
            }
            metadata.symbol_table_offset = Some(offset);
            metadata.symbol_entry_size = Some(entry_size);
        }
        _ => return Err(Mod0Error::InvalidDynamicPointer(DT_SYMTAB)),
    }

    if !metadata.needed_string_offsets.is_empty() {
        let offset = metadata.string_table_offset.ok_or(Mod0Error::MissingStringTable)?;
        let size = metadata.string_table_size.ok_or(Mod0Error::MissingStringTable)?;
        for needed in &metadata.needed_string_offsets {
            let needed = u64::from(*needed);
            if needed >= size {
                return Err(Mod0Error::NeededStringOutOfBounds);
            }
            let scan = (size - needed).min(MOD0_MAX_NEEDED_NAME_BYTES as u64);
            let mut terminated = false;
            for byte_index in 0..scan {
                let image_offset = offset.checked_add(needed)
                    .and_then(|value| value.checked_add(byte_index))
                    .ok_or(Mod0Error::InvalidStringTable)?;
                let address = module_base.checked_add(image_offset)
                    .ok_or(Mod0Error::InvalidStringTable)?;
                let mut value = [0u8; 1];
                memory.read(address, &mut value).map_err(Mod0Error::Memory)?;
                if value[0] == 0 {
                    terminated = true;
                    break;
                }
            }
            if !terminated {
                return Err(Mod0Error::NeededStringUnterminated);
            }
        }
    }

    Ok(metadata)
}

/// Parse MOD0 and its bounded ELF64 dynamic table from an already mapped NSO
/// image. MOD0 must be located by a separate format-aware locator and supplied
/// as an image-relative offset; this parser never scans arbitrary code for a
/// magic value. MOD0 relative fields and dynamic pointers are range checked.
pub fn parse_mod0_image(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    mod0_offset: u64,
) -> Result<Mod0ImageMetadata, Mod0Error> {
    if image_size == 0 {
        return Err(Mod0Error::InvalidImageRange);
    }
    module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;

    let header = read_mod0_header(memory, module_base, image_size, mod0_offset)?;
    let bss = relative_range(
        mod0_offset, header.bss_start_offset, header.bss_end_offset, image_size,
    )?;
    let eh_frame_header = relative_range(
        mod0_offset,
        header.eh_frame_header_start_offset,
        header.eh_frame_header_end_offset,
        image_size,
    )?;
    let module_object_offset = if header.module_object_start_offset == 0 {
        None
    } else {
        let offset = add_signed_relative(mod0_offset, header.module_object_start_offset)?;
        if offset >= image_size {
            return Err(Mod0Error::InvalidImageRange);
        }
        Some(offset)
    };

    let dynamic = parse_dynamic(memory, module_base, image_size, header)?;
    Ok(Mod0ImageMetadata {
        header, bss, eh_frame_header, module_object_offset, dynamic,
    })
}

/// Return one expanded image-relative target decoded from DT_RELR.
pub fn read_mod0_relr_target(
    metadata: &Mod0ImageMetadata,
    index: usize,
) -> Result<u64, Mod0Error> {
    metadata.dynamic.relr_target_offsets
        .get(index)
        .copied()
        .ok_or(Mod0Error::RelocationIndexOutOfRange)
}

/// Read one supported AArch64 Elf64_Rela record. Symbol-based relocations
/// can be inspected here, but cannot be applied without a module resolver.
pub fn read_mod0_relocation(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    metadata: &Mod0ImageMetadata,
    index: u64,
) -> Result<Mod0Rela, Mod0Error> {
    module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;
    let table = metadata.dynamic.relocation_table.ok_or(Mod0Error::InvalidRelaTable)?;
    if index >= table.entry_count() {
        return Err(Mod0Error::RelocationIndexOutOfRange);
    }

    let offset = index.checked_mul(table.entry_size)
        .and_then(|value| table.offset.checked_add(value))
        .ok_or(Mod0Error::InvalidRelaTable)?;
    let record_end = offset.checked_add(MOD0_RELA_ENTRY_SIZE as u64)
        .ok_or(Mod0Error::InvalidRelaTable)?;
    if record_end > image_size || offset & 7 != 0 {
        return Err(Mod0Error::InvalidRelaTable);
    }

    let address = module_base.checked_add(offset).ok_or(Mod0Error::InvalidRelaTable)?;
    let target = read_u64(memory, address)?;
    let info = read_u64(memory, address + 8)?;
    let addend = read_i64(memory, address + 16)?;
    let symbol_index = (info >> 32) as u32;
    let relocation_type = info as u32;

    if !matches!(
        relocation_type,
        R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT | R_AARCH64_JUMP_SLOT | R_AARCH64_RELATIVE
    ) {
        return Err(Mod0Error::UnsupportedRelocationType(relocation_type));
    }
    if target & 7 != 0 || target.checked_add(8).filter(|end| *end <= image_size).is_none() {
        return Err(Mod0Error::InvalidRelocationTarget);
    }
    if relocation_type == R_AARCH64_RELATIVE && symbol_index != 0 {
        return Err(Mod0Error::RelativeRelocationHasSymbol);
    }
    if relocation_type != R_AARCH64_RELATIVE && metadata.dynamic.symbol_table_offset.is_none() {
        return Err(Mod0Error::InvalidDynamicPointer(DT_SYMTAB));
    }

    Ok(Mod0Rela { offset: target, symbol_index, relocation_type, addend })
}

/// Summary of relative relocations committed to guest memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AppliedMod0Relocations {
    pub rela_relative_count: usize,
    pub relr_relative_count: usize,
}

/// One staged 64-bit relocation write.
#[derive(Clone, Copy)]
struct RelocationPatch {
    target_offset: u64,
    guest_address: u64,
    value: [u8; 8],
}

fn target_in_writable_ranges(
    memory: &GuestMemory,
    module_base: u64,
    target: u64,
    image_size: u64,
    writable_ranges: &[Mod0Range],
) -> Result<(), Mod0Error> {
    let target_end = target.checked_add(8).ok_or(Mod0Error::InvalidRelocationTarget)?;
    if target & 7 != 0 || target_end > image_size {
        return Err(Mod0Error::InvalidRelocationTarget);
    }
    let policy_allows_target = writable_ranges.iter().any(|range| {
        range.start <= range.end
            && range.end <= image_size
            && target >= range.start
            && target_end <= range.end
    });
    if !policy_allows_target {
        if writable_ranges.iter().any(|range| range.start > range.end || range.end > image_size) {
            return Err(Mod0Error::InvalidImageRange);
        }
        return Err(Mod0Error::RelocationTargetNotWritable);
    }

    let guest_address = module_base.checked_add(target)
        .ok_or(Mod0Error::InvalidRelocationTarget)?;
    memory.validate_writable_range(guest_address, 8).map_err(Mod0Error::Memory)
}

fn relative_value_from_signed_addend(
    module_base: u64,
    image_size: u64,
    addend: i64,
) -> Result<u64, Mod0Error> {
    let module_end = module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;
    let value = if addend >= 0 {
        module_base.checked_add(addend as u64)
    } else {
        module_base.checked_sub(addend.unsigned_abs())
    }
    .ok_or(Mod0Error::RelocationValueOutsideImage)?;
    if value < module_base || value >= module_end {
        return Err(Mod0Error::RelocationValueOutsideImage);
    }
    Ok(value)
}

fn relative_value_from_relr_addend(
    module_base: u64,
    image_size: u64,
    addend: u64,
) -> Result<u64, Mod0Error> {
    let module_end = module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;
    let value = module_base.checked_add(addend).ok_or(Mod0Error::RelocationValueOutsideImage)?;
    if value < module_base || value >= module_end {
        return Err(Mod0Error::RelocationValueOutsideImage);
    }
    Ok(value)
}

/// Apply AArch64 R_RELATIVE entries from RELA and expanded targets from RELR.
///
/// Targets must lie wholly inside one of the caller-supplied image-relative
/// writable data/BSS ranges. ABS64, GLOB_DAT and JUMP_SLOT require a symbol
/// resolver and fail closed here. Every patch is staged before one atomic
/// loader-only multi-write; errors leave guest memory unchanged.
pub fn apply_mod0_relative_relocations(
    memory: &mut GuestMemory,
    module_base: u64,
    image_size: u64,
    metadata: &Mod0ImageMetadata,
    writable_ranges: &[Mod0Range],
) -> Result<AppliedMod0Relocations, Mod0Error> {
    if image_size == 0 {
        return Err(Mod0Error::InvalidImageRange);
    }
    module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;

    for range in writable_ranges {
        if range.start > range.end || range.end > image_size {
            return Err(Mod0Error::InvalidImageRange);
        }
    }

    let rela_count = metadata.dynamic.relocation_table
        .map(Mod0RelocationTable::entry_count)
        .unwrap_or(0);
    if rela_count > MOD0_MAX_RELOCATION_ENTRIES as u64 {
        return Err(Mod0Error::TooManyRelocations);
    }
    let relr_count = u64::try_from(metadata.dynamic.relr_target_offsets.len())
        .map_err(|_| Mod0Error::TooManyRelocations)?;
    let maximum_count = rela_count.checked_add(relr_count)
        .ok_or(Mod0Error::TooManyRelocations)?;
    if maximum_count > (MOD0_MAX_RELOCATION_ENTRIES as u64).saturating_mul(2) {
        return Err(Mod0Error::TooManyRelocations);
    }

    let reserve = usize::try_from(maximum_count).map_err(|_| Mod0Error::TooManyRelocations)?;
    let mut patches = Vec::<RelocationPatch>::new();
    patches.try_reserve_exact(reserve).map_err(|_| Mod0Error::TooManyRelocations)?;

    for index in 0..rela_count {
        let relocation = read_mod0_relocation(
            memory,
            module_base,
            image_size,
            metadata,
            index,
        )?;
        if relocation.relocation_type != R_AARCH64_RELATIVE {
            return Err(Mod0Error::SymbolRelocationRequiresResolver(relocation.relocation_type));
        }
        if relocation.symbol_index != 0 {
            return Err(Mod0Error::RelativeRelocationHasSymbol);
        }
        target_in_writable_ranges(memory, module_base, relocation.offset, image_size, writable_ranges)?;
        let value = relative_value_from_signed_addend(module_base, image_size, relocation.addend)?;
        let guest_address = module_base.checked_add(relocation.offset)
            .ok_or(Mod0Error::InvalidRelocationTarget)?;
        patches.push(RelocationPatch {
            target_offset: relocation.offset,
            guest_address,
            value: value.to_le_bytes(),
        });
    }

    for target_offset in &metadata.dynamic.relr_target_offsets {
        target_in_writable_ranges(memory, module_base, *target_offset, image_size, writable_ranges)?;
        let guest_address = module_base.checked_add(*target_offset)
            .ok_or(Mod0Error::InvalidRelocationTarget)?;
        let addend = memory.read_u64(guest_address).map_err(Mod0Error::Memory)?;
        let value = relative_value_from_relr_addend(module_base, image_size, addend)?;
        patches.push(RelocationPatch {
            target_offset: *target_offset,
            guest_address,
            value: value.to_le_bytes(),
        });
    }

    patches.sort_unstable_by_key(|patch| patch.target_offset);
    for pair in patches.windows(2) {
        if pair[0].target_offset == pair[1].target_offset {
            return Err(Mod0Error::DuplicateRelocationTarget);
        }
    }

    let mut writes = Vec::<(u64, [u8; 8])>::new();
    writes.try_reserve_exact(patches.len()).map_err(|_| Mod0Error::TooManyRelocations)?;
    for patch in &patches {
        writes.push((patch.guest_address, patch.value));
    }
    memory.initialize_many_u64(&writes).map_err(Mod0Error::Memory)?;

    Ok(AppliedMod0Relocations {
        rela_relative_count: usize::try_from(rela_count).map_err(|_| Mod0Error::TooManyRelocations)?,
        relr_relative_count: metadata.dynamic.relr_target_offsets.len(),
    })
}

pub fn abi_self_check() -> bool {
    MOD0_HEADER_SIZE == 0x1c
        && MOD0_DYNAMIC_ENTRY_SIZE == 0x10
        && MOD0_RELA_ENTRY_SIZE == 0x18
        && MOD0_RELR_ENTRY_SIZE == 8
        && MOD0_MAX_RELOCATION_ENTRIES == 1_000_000
        && MOD0_MAX_DYNAMIC_ENTRIES == 4096
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::Permissions;

    const BASE: u64 = 0x0400_0000;
    const IMAGE_SIZE: usize = 0x5000;
    const LARGE_IMAGE_SIZE: usize = 0x12000;
    const MOD0_OFFSET: usize = 0x100;
    const DYNAMIC_OFFSET: usize = 0x100;
    const STRTAB_OFFSET: usize = 0x800;
    const RELA_OFFSET: usize = 0x1000;
    const RELR_OFFSET: usize = 0x1200;

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_i64(bytes: &mut [u8], offset: usize, value: i64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_dynamic(bytes: &mut [u8], offset: usize, tag: i64, value: u64) {
        put_i64(bytes, offset, tag);
        put_u64(bytes, offset + 8, value);
    }

    fn fixture() -> Vec<u8> {
        let mut image = vec![0u8; IMAGE_SIZE];
        put_u32(&mut image, MOD0_OFFSET, MOD0_MAGIC);
        put_u32(&mut image, MOD0_OFFSET + 4, DYNAMIC_OFFSET as u32);
        put_u32(&mut image, MOD0_OFFSET + 8, 0x3000);
        put_u32(&mut image, MOD0_OFFSET + 12, 0x3800);
        put_u32(&mut image, MOD0_OFFSET + 16, 0x4000);
        put_u32(&mut image, MOD0_OFFSET + 20, 0x4100);
        put_u32(&mut image, MOD0_OFFSET + 24, 0x500);

        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        let entries = [
            (DT_STRTAB, STRTAB_OFFSET as u64),
            (DT_STRSZ, 0x100),
            (DT_NEEDED, 0x10),
            (DT_SYMTAB, 0x900),
            (DT_SYMENT, 24),
            (DT_RELA, RELA_OFFSET as u64),
            (DT_RELASZ, MOD0_RELA_ENTRY_SIZE as u64),
            (DT_RELAENT, MOD0_RELA_ENTRY_SIZE as u64),
            (DT_RELR, RELR_OFFSET as u64),
            (DT_RELRSZ, (2 * MOD0_RELR_ENTRY_SIZE) as u64),
            (DT_RELRENT, MOD0_RELR_ENTRY_SIZE as u64),
            (DT_NULL, 0),
        ];
        for (index, (tag, value)) in entries.into_iter().enumerate() {
            put_dynamic(&mut image, dynamic + index * MOD0_DYNAMIC_ENTRY_SIZE, tag, value);
        }
        image[STRTAB_OFFSET + 0x10..STRTAB_OFFSET + 0x18].copy_from_slice(b"libnx.so");
        image[STRTAB_OFFSET + 0x18] = 0;
        put_u64(&mut image, RELA_OFFSET, 0x2800);
        put_u64(&mut image, RELA_OFFSET + 8, u64::from(R_AARCH64_RELATIVE));
        put_i64(&mut image, RELA_OFFSET + 16, 0x1234);
        // A direct RELR offset followed by a bitmap with bits zero and two set.
        put_u64(&mut image, RELR_OFFSET, 0x2900);
        put_u64(&mut image, RELR_OFFSET + 8, 0b1011);
        image
    }

    fn mapped(bytes: &[u8]) -> GuestMemory {
        let mut memory = GuestMemory::new(bytes.len() as u64).unwrap();
        memory.map(BASE, bytes.len(), Permissions::READ_WRITE, Some(bytes)).unwrap();
        memory
    }

    #[test]
    fn applies_rela_relative_and_relr_transactionally_to_writable_data() {
        let mut image = fixture();
        put_u64(&mut image, 0x2900, 0x20);
        put_u64(&mut image, 0x2908, 0x30);
        put_u64(&mut image, 0x2918, 0x40);

        let mut memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let writable = [Mod0Range { start: 0x2800, end: 0x2920 }];
        let applied = apply_mod0_relative_relocations(
            &mut memory, BASE, IMAGE_SIZE as u64, &parsed, &writable,
        ).unwrap();

        assert_eq!(applied, AppliedMod0Relocations {
            rela_relative_count: 1,
            relr_relative_count: 3,
        });
        assert_eq!(memory.read_u64(BASE + 0x2800).unwrap(), BASE + 0x1234);
        assert_eq!(memory.read_u64(BASE + 0x2900).unwrap(), BASE + 0x20);
        assert_eq!(memory.read_u64(BASE + 0x2908).unwrap(), BASE + 0x30);
        assert_eq!(memory.read_u64(BASE + 0x2918).unwrap(), BASE + 0x40);
    }

    #[test]
    fn rejects_symbol_relocations_before_any_guest_bytes_change() {
        let mut image = fixture();
        put_u64(&mut image, RELA_OFFSET + 8, (1u64 << 32) | u64::from(R_AARCH64_GLOB_DAT));
        put_u64(&mut image, 0x2900, 0x20);
        let mut memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let writable = [Mod0Range { start: 0x2800, end: 0x2920 }];
        let original_rela_target = memory.read_u64(BASE + 0x2800).unwrap();
        let original_relr_target = memory.read_u64(BASE + 0x2900).unwrap();

        assert_eq!(
            apply_mod0_relative_relocations(&mut memory, BASE, IMAGE_SIZE as u64, &parsed, &writable),
            Err(Mod0Error::SymbolRelocationRequiresResolver(R_AARCH64_GLOB_DAT))
        );
        assert_eq!(memory.read_u64(BASE + 0x2800).unwrap(), original_rela_target);
        assert_eq!(memory.read_u64(BASE + 0x2900).unwrap(), original_relr_target);
    }

    #[test]
    fn rejects_targets_in_actual_read_only_guest_regions_even_when_policy_allows_them() {
        let image = fixture();
        let mut memory = GuestMemory::new(IMAGE_SIZE as u64).unwrap();
        memory.map(BASE, IMAGE_SIZE, Permissions::READ, Some(&image)).unwrap();
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let original = memory.read_u64(BASE + 0x2800).unwrap();

        assert_eq!(
            apply_mod0_relative_relocations(
                &mut memory,
                BASE,
                IMAGE_SIZE as u64,
                &parsed,
                &[Mod0Range { start: 0x2800, end: 0x2920 }],
            ),
            Err(Mod0Error::Memory(MemoryError::PermissionDenied))
        );
        assert_eq!(memory.read_u64(BASE + 0x2800).unwrap(), original);
    }

    #[test]
    fn rejects_read_only_and_duplicate_relocation_targets_without_writes() {
        let mut image = fixture();
        put_u64(&mut image, 0x2900, 0x20);
        let mut memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let original = memory.read_u64(BASE + 0x2800).unwrap();

        assert_eq!(
            apply_mod0_relative_relocations(
                &mut memory, BASE, IMAGE_SIZE as u64, &parsed,
                &[Mod0Range { start: 0x2900, end: 0x2920 }],
            ),
            Err(Mod0Error::RelocationTargetNotWritable)
        );
        assert_eq!(memory.read_u64(BASE + 0x2800).unwrap(), original);

        let mut image = fixture();
        put_u64(&mut image, RELA_OFFSET, 0x2900);
        put_u64(&mut image, 0x2900, 0x20);
        let mut memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(
            apply_mod0_relative_relocations(
                &mut memory, BASE, IMAGE_SIZE as u64, &parsed,
                &[Mod0Range { start: 0x2800, end: 0x2920 }],
            ),
            Err(Mod0Error::DuplicateRelocationTarget)
        );
        assert_eq!(memory.read_u64(BASE + 0x2900).unwrap(), 0x20);
    }

    #[test]
    fn rejects_relative_values_outside_module_image_without_writes() {
        let mut image = fixture();
        put_i64(&mut image, RELA_OFFSET + 16, IMAGE_SIZE as i64);
        let mut memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let original = memory.read_u64(BASE + 0x2800).unwrap();
        assert_eq!(
            apply_mod0_relative_relocations(
                &mut memory, BASE, IMAGE_SIZE as u64, &parsed,
                &[Mod0Range { start: 0x2800, end: 0x2920 }],
            ),
            Err(Mod0Error::RelocationValueOutsideImage)
        );
        assert_eq!(memory.read_u64(BASE + 0x2800).unwrap(), original);
    }

    #[test]
    fn parses_mod0_dynamic_strings_and_relocation_metadata() {
        let memory = mapped(&fixture());
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(parsed.header.dynamic_offset, DYNAMIC_OFFSET as i32);
        assert_eq!(parsed.bss, Mod0Range { start: 0x3100, end: 0x3900 });
        assert_eq!(parsed.eh_frame_header, Mod0Range { start: 0x4100, end: 0x4200 });
        assert_eq!(parsed.module_object_offset, Some(0x600));
        assert_eq!(parsed.dynamic.dynamic_entry_count, 12);
        assert_eq!(
            parsed.dynamic.relr_table,
            Some(Mod0RelocationTable {
                offset: RELR_OFFSET as u64,
                size: (2 * MOD0_RELR_ENTRY_SIZE) as u64,
                entry_size: MOD0_RELR_ENTRY_SIZE as u64,
            })
        );
        assert_eq!(parsed.dynamic.relr_target_offsets, vec![0x2900, 0x2908, 0x2918]);
        assert_eq!(read_mod0_relr_target(&parsed, 2), Ok(0x2918));
        assert_eq!(parsed.dynamic.needed_string_offsets, vec![0x10]);
        assert_eq!(
            parsed.dynamic.relocation_table,
            Some(Mod0RelocationTable { offset: RELA_OFFSET as u64, size: 24, entry_size: 24 })
        );
        assert_eq!(
            read_mod0_relocation(&memory, BASE, IMAGE_SIZE as u64, &parsed, 0).unwrap(),
            Mod0Rela {
                offset: 0x2800,
                symbol_index: 0,
                relocation_type: R_AARCH64_RELATIVE,
                addend: 0x1234,
            }
        );
    }

    #[test]
    fn rejects_incomplete_and_malformed_relr_tables() {
        let mut image = fixture();
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        put_dynamic(&mut image, dynamic + 10 * MOD0_DYNAMIC_ENTRY_SIZE, DT_NULL, 0);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::IncompleteRelrMetadata)
        );

        let mut image = fixture();
        put_dynamic(&mut image, dynamic + 10 * MOD0_DYNAMIC_ENTRY_SIZE, DT_RELRENT, 16);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidRelrEntrySize)
        );

        let mut image = fixture();
        put_u64(&mut image, RELR_OFFSET, 1);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidRelrTable)
        );

        let mut image = fixture();
        put_u64(&mut image, RELR_OFFSET, IMAGE_SIZE as u64);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidRelrTable)
        );
    }

    #[test]
    fn supports_signed_mod0_offsets_and_zero_module_object_sentinel() {
        let mut image = fixture();
        let mod0 = MOD0_OFFSET;
        // The EH-frame range is before the MOD0 header, expressed by signed
        // negative offsets. A zero module-object field means no runtime slot.
        put_u32(&mut image, mod0 + 16, (-0x80i32) as u32);
        put_u32(&mut image, mod0 + 20, (-0x70i32) as u32);
        put_u32(&mut image, mod0 + 24, 0);

        let memory = mapped(&image);
        let parsed = parse_mod0_image(
            &memory,
            BASE,
            IMAGE_SIZE as u64,
            MOD0_OFFSET as u64,
        ).unwrap();
        assert_eq!(parsed.eh_frame_header, Mod0Range { start: 0x80, end: 0x90 });
        assert_eq!(parsed.module_object_offset, None);
    }

    #[test]
    fn rejects_signed_relative_underflow() {
        let mut image = fixture();
        put_u32(&mut image, MOD0_OFFSET + 16, i32::MIN as u32);
        put_u32(&mut image, MOD0_OFFSET + 20, 0);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidImageRange)
        );
    }

    #[test]
    fn rejects_invalid_magic_alignment_and_header_ranges() {
        let mut image = fixture();
        image[MOD0_OFFSET..MOD0_OFFSET + 4].copy_from_slice(b"BAD!");
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::InvalidMagic));

        let memory = mapped(&fixture());
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, (MOD0_OFFSET + 1) as u64).err(), Some(Mod0Error::InvalidMod0Alignment));
        assert_eq!(parse_mod0_image(&memory, BASE, 0x110, MOD0_OFFSET as u64).err(), Some(Mod0Error::InvalidImageRange));
    }

    #[test]
    fn rejects_bss_and_exception_frame_ranges_outside_image() {
        let mut image = fixture();
        put_u32(&mut image, MOD0_OFFSET + 12, 0x6000);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::InvalidImageRange));

        let mut image = fixture();
        put_u32(&mut image, MOD0_OFFSET + 20, 0x6000);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::InvalidImageRange));
    }

    #[test]
    fn rejects_duplicate_dynamic_tags_and_unterminated_tables() {
        let mut image = fixture();
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        put_dynamic(&mut image, dynamic + 8 * 16, DT_RELA, RELA_OFFSET as u64);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::DuplicateDynamicTag(DT_RELA)));

        let mut image = vec![0u8; LARGE_IMAGE_SIZE];
        put_u32(&mut image, MOD0_OFFSET, MOD0_MAGIC);
        put_u32(&mut image, MOD0_OFFSET + 4, DYNAMIC_OFFSET as u32);
        put_u32(&mut image, MOD0_OFFSET + 8, 0x3000);
        put_u32(&mut image, MOD0_OFFSET + 12, 0x3800);
        put_u32(&mut image, MOD0_OFFSET + 16, 0x4000);
        put_u32(&mut image, MOD0_OFFSET + 20, 0x4100);
        put_u32(&mut image, MOD0_OFFSET + 24, 0x500);
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        for index in 0..MOD0_MAX_DYNAMIC_ENTRIES {
            put_dynamic(&mut image, dynamic + index * 16, 0x7000 + index as i64, 0);
        }
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, LARGE_IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::DynamicTableUnterminated)
        );
    }

    #[test]
    fn rejects_incomplete_or_malformed_relocation_metadata() {
        let mut image = fixture();
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        put_dynamic(&mut image, dynamic + 7 * 16, DT_NULL, 0);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::IncompleteRelaMetadata));

        let mut image = fixture();
        put_dynamic(&mut image, dynamic + 7 * 16, DT_RELAENT, 16);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::InvalidRelaEntrySize));
    }

    #[test]
    fn rejects_unterminated_needed_string_and_invalid_relocation_reads() {
        let mut image = fixture();
        image[STRTAB_OFFSET + 0xff] = b'X';
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        put_dynamic(&mut image, dynamic + 2 * 16, DT_NEEDED, 0xff);
        let memory = mapped(&image);
        assert_eq!(parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(), Some(Mod0Error::NeededStringUnterminated));

        let memory = mapped(&fixture());
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(read_mod0_relocation(&memory, BASE, IMAGE_SIZE as u64, &parsed, 1).err(), Some(Mod0Error::RelocationIndexOutOfRange));
    }

    #[test]
    fn rejects_unsupported_relocation_kind_and_invalid_target() {
        let mut image = fixture();
        put_u64(&mut image, RELA_OFFSET + 8, 0xdead);
        let memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(read_mod0_relocation(&memory, BASE, IMAGE_SIZE as u64, &parsed, 0).err(), Some(Mod0Error::UnsupportedRelocationType(0xdead)));

        let mut image = fixture();
        put_u64(&mut image, RELA_OFFSET, 0x4fff);
        let memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(read_mod0_relocation(&memory, BASE, IMAGE_SIZE as u64, &parsed, 0).err(), Some(Mod0Error::InvalidRelocationTarget));
    }
}
