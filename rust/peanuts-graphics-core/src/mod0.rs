//! Bounded parser for the Switch MOD0 module header and ELF64 dynamic metadata.
//!
//! This module inspects a module that has already been mapped by the Rust NSO
//! loader. It validates MOD0's relative ranges, bounds the dynamic table,
//! extracts RELA/string/symbol metadata, and exposes checked relocation reads.
//! It deliberately does not apply relocations, resolve imported symbols, or
//! choose the program entry point; those are later process-loader operations.

use std::collections::HashSet;

use crate::{
    guest_memory::{GuestMemory, MemoryError, Permissions, PAGE_SIZE},
    nso::{NsoArchive, NsoSegmentKind},
    nso_loader::LoadedNsoModule,
};

pub const MOD0_HEADER_SIZE: usize = 0x1c;
pub const MOD0_LNY1_EXTENT_SIZE: usize = 0x34;
pub const MOD0_LNY2_EXTENT_SIZE: usize = 0x40;
pub const MOD0_DYNAMIC_ENTRY_SIZE: usize = 0x10;
pub const MOD0_RELA_ENTRY_SIZE: usize = 0x18;
pub const MOD0_RELR_ENTRY_SIZE: usize = 8;
pub const MOD0_MAX_RELOCATION_ENTRIES: usize = 1_000_000;
pub const MOD0_MAX_DYNAMIC_ENTRIES: usize = 4096;
pub const MOD0_MAX_NEEDED_ENTRIES: usize = 256;
pub const MOD0_MAX_NEEDED_NAME_BYTES: usize = 256;
pub const MOD0_MAX_DYNAMIC_SYMBOLS: u32 = 262_144;
pub const MOD0_MAX_SYMBOL_NAME_BYTES: usize = 1024;
pub const MOD0_ELF64_SYMBOL_SIZE: u64 = 24;

const MOD0_MAGIC: u32 = u32::from_le_bytes(*b"MOD0");
const LNY0_MAGIC: u32 = u32::from_le_bytes(*b"LNY0");
const LNY1_MAGIC: u32 = u32::from_le_bytes(*b"LNY1");
const LNY2_MAGIC: u32 = u32::from_le_bytes(*b"LNY2");
const LNY2_SUPPORTED_VERSION: u32 = 1;
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_HASH: i64 = 4;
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

const SHN_UNDEF: u16 = 0;
const SHN_ABS: u16 = 0xfff1;
const SHN_COMMON: u16 = 0xfff2;

pub const R_AARCH64_NONE: u32 = 0;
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
    InvalidLnyLayout,
    UnsupportedLnyVersion,
    InvalidGotRange,
    InvalidRelroRange,
    UnalignedRelroRange,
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
    MissingSymbolHashTable,
    InvalidSysvHashTable,
    TooManyDynamicSymbols,
    InvalidSymbolEntry,
    SymbolIndexOutOfRange,
    SymbolNameOutOfBounds,
    SymbolNameUnterminated,
    UnsupportedRelocationType(u32),
    InvalidRelocationTarget,
    RelativeRelocationHasSymbol,
    RelocationIndexOutOfRange,
    AllocationFailure,
    RelocationTargetOutsideWritableData,
    DuplicateRelocationTarget,
    RelocationArithmeticOverflow,
    RelocationValueOutOfImage,
    SymbolRelocationUnsupported,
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
    pub hash_table_offset: Option<u64>,
    pub symbol_count: Option<u32>,
    pub needed_string_offsets: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mod0ImageMetadata {
    pub header: Mod0Header,
    pub bss: Mod0Range,
    pub eh_frame_header: Mod0Range,
    /// Image-relative module-object slot. None means the MOD0 field was zero.
    pub module_object_offset: Option<u64>,
    /// Optional LNY0/LNY1 metadata. Both extension markers are required.
    pub extensions: Option<Mod0Extensions>,
    pub dynamic: Mod0DynamicMetadata,
}

/// Validated MOD0 homebrew extensions. Ranges are image-relative.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mod0Extensions {
    pub got: Mod0Range,
    pub relro: Mod0Range,
    /// Present only when an LNY2 marker follows LNY1.
    pub version: Option<u32>,
}

/// Validated ELF64 dynamic symbol record. Numeric binding/type/visibility
/// fields retain their ELF values so callers can apply policy without
/// interpreting unvalidated table bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mod0Symbol {
    pub name_offset: u32,
    pub binding: u8,
    pub symbol_type: u8,
    pub visibility: u8,
    pub section_index: u16,
    pub value: u64,
    pub size: u64,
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

fn parse_mod0_extensions(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    mod0_offset: u64,
) -> Result<Option<Mod0Extensions>, Mod0Error> {
    let lny0_offset = mod0_offset
        .checked_add(MOD0_HEADER_SIZE as u64)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    let lny0_end = lny0_offset.checked_add(4)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    if lny0_end > image_size {
        return Ok(None);
    }

    let lny0_address = module_base.checked_add(lny0_offset)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    if read_u32(memory, lny0_address)? != LNY0_MAGIC {
        // libnx only enables the extension when both LNY0 and LNY1 are present.
        return Ok(None);
    }

    let extension_end = mod0_offset
        .checked_add(MOD0_LNY1_EXTENT_SIZE as u64)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    if extension_end > image_size {
        return Err(Mod0Error::InvalidLnyLayout);
    }

    let lny1_offset = mod0_offset.checked_add(0x28)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    let lny1_address = module_base.checked_add(lny1_offset)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    if read_u32(memory, lny1_address)? != LNY1_MAGIC {
        return Err(Mod0Error::InvalidLnyLayout);
    }

    // LNY0: signed GOT start/end displacements at +0x20/+0x24.
    let got = relative_range(
        mod0_offset,
        read_i32(memory, module_base + mod0_offset + 0x20)?,
        read_i32(memory, module_base + mod0_offset + 0x24)?,
        image_size,
    )?;

    // LNY1: signed RELRO start/end displacements at +0x2c/+0x30.
    let relro = relative_range(
        mod0_offset,
        read_i32(memory, module_base + mod0_offset + 0x2c)?,
        read_i32(memory, module_base + mod0_offset + 0x30)?,
        image_size,
    )?;

    let lny2_offset = mod0_offset.checked_add(0x34)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    let lny2_magic_end = lny2_offset.checked_add(4)
        .ok_or(Mod0Error::InvalidLnyLayout)?;
    let mut version = None;
    if lny2_magic_end <= image_size {
        let lny2_address = module_base.checked_add(lny2_offset)
            .ok_or(Mod0Error::InvalidLnyLayout)?;
        if read_u32(memory, lny2_address)? == LNY2_MAGIC {
            let lny2_end = mod0_offset
                .checked_add(MOD0_LNY2_EXTENT_SIZE as u64)
                .ok_or(Mod0Error::InvalidLnyLayout)?;
            if lny2_end > image_size {
                return Err(Mod0Error::InvalidLnyLayout);
            }
            let found_version = read_u32(memory, module_base + mod0_offset + 0x38)?;
            let reserved = read_u32(memory, module_base + mod0_offset + 0x3c)?;
            if found_version != LNY2_SUPPORTED_VERSION || reserved != 0 {
                return Err(Mod0Error::UnsupportedLnyVersion);
            }
            version = Some(found_version);
        }
    }

    Ok(Some(Mod0Extensions { got, relro, version }))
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
    let mut hash_table_offset = None;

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
                hash_table_offset,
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
            DT_HASH => set_unique(&mut hash_table_offset, value, tag)?,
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

/// Validate an ELF SysV DT_HASH table and return its nchain symbol count.
/// Every bucket/chain index is checked before the count is trusted.
fn parse_sysv_hash_symbol_count(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    hash_offset: u64,
) -> Result<u32, Mod0Error> {
    if hash_offset & 3 != 0 {
        return Err(Mod0Error::InvalidSysvHashTable);
    }
    validate_range(hash_offset, 8, image_size)
        .map_err(|_| Mod0Error::InvalidSysvHashTable)?;
    let address = module_base.checked_add(hash_offset)
        .ok_or(Mod0Error::InvalidSysvHashTable)?;
    let bucket_count = read_u32(memory, address)?;
    let symbol_count = read_u32(memory, address + 4)?;
    if bucket_count == 0 || symbol_count == 0 || symbol_count > MOD0_MAX_DYNAMIC_SYMBOLS {
        return Err(if symbol_count > MOD0_MAX_DYNAMIC_SYMBOLS {
            Mod0Error::TooManyDynamicSymbols
        } else {
            Mod0Error::InvalidSysvHashTable
        });
    }

    let word_count = u64::from(bucket_count)
        .checked_add(u64::from(symbol_count))
        .ok_or(Mod0Error::InvalidSysvHashTable)?;
    let table_size = 8u64
        .checked_add(word_count.checked_mul(4).ok_or(Mod0Error::InvalidSysvHashTable)?)
        .ok_or(Mod0Error::InvalidSysvHashTable)?;
    validate_range(hash_offset, table_size, image_size)
        .map_err(|_| Mod0Error::InvalidSysvHashTable)?;

    let buckets_start = address.checked_add(8).ok_or(Mod0Error::InvalidSysvHashTable)?;
    for index in 0..bucket_count {
        let entry = buckets_start.checked_add(u64::from(index) * 4)
            .ok_or(Mod0Error::InvalidSysvHashTable)?;
        let symbol = read_u32(memory, entry)?;
        if symbol >= symbol_count && symbol != 0 {
            return Err(Mod0Error::InvalidSysvHashTable);
        }
    }

    let chains_start = buckets_start
        .checked_add(u64::from(bucket_count) * 4)
        .ok_or(Mod0Error::InvalidSysvHashTable)?;
    for index in 0..symbol_count {
        let entry = chains_start.checked_add(u64::from(index) * 4)
            .ok_or(Mod0Error::InvalidSysvHashTable)?;
        let next = read_u32(memory, entry)?;
        if next >= symbol_count && next != 0 {
            return Err(Mod0Error::InvalidSysvHashTable);
        }
    }

    Ok(symbol_count)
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
    hash_table_offset: Option<u64>,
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

    match (symtab_offset, sym_entry_size, hash_table_offset) {
        (None, None, None) => {}
        (Some(offset), Some(entry_size), Some(hash_offset)) => {
            if entry_size != MOD0_ELF64_SYMBOL_SIZE {
                return Err(Mod0Error::InvalidDynamicPointer(DT_SYMENT));
            }
            if offset >= image_size || offset & 7 != 0 {
                return Err(Mod0Error::InvalidDynamicPointer(DT_SYMTAB));
            }
            let symbol_count = parse_sysv_hash_symbol_count(
                memory, module_base, image_size, hash_offset,
            )?;
            let symbol_bytes = u64::from(symbol_count)
                .checked_mul(entry_size)
                .ok_or(Mod0Error::TooManyDynamicSymbols)?;
            validate_range(offset, symbol_bytes, image_size)
                .map_err(|_| Mod0Error::InvalidDynamicPointer(DT_SYMTAB))?;
            metadata.symbol_table_offset = Some(offset);
            metadata.symbol_entry_size = Some(entry_size);
            metadata.hash_table_offset = Some(hash_offset);
            metadata.symbol_count = Some(symbol_count);
        }
        (Some(_), Some(_), None) => return Err(Mod0Error::MissingSymbolHashTable),
        (None, None, Some(_)) => return Err(Mod0Error::InvalidDynamicPointer(DT_HASH)),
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

    let extensions = parse_mod0_extensions(memory, module_base, image_size, mod0_offset)?;
    let dynamic = parse_dynamic(memory, module_base, image_size, header)?;
    Ok(Mod0ImageMetadata {
        header, bss, eh_frame_header, module_object_offset, extensions, dynamic,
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

/// Read and validate one Elf64_Sym from the bounded DT_SYMTAB table.
pub fn read_mod0_symbol(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    metadata: &Mod0ImageMetadata,
    index: u32,
) -> Result<Mod0Symbol, Mod0Error> {
    module_base.checked_add(image_size).ok_or(Mod0Error::InvalidImageRange)?;
    let symbol_count = metadata.dynamic.symbol_count.ok_or(Mod0Error::MissingSymbolHashTable)?;
    if index >= symbol_count {
        return Err(Mod0Error::SymbolIndexOutOfRange);
    }
    let table = metadata.dynamic.symbol_table_offset.ok_or(Mod0Error::InvalidDynamicPointer(DT_SYMTAB))?;
    let entry_size = metadata.dynamic.symbol_entry_size.ok_or(Mod0Error::InvalidDynamicPointer(DT_SYMENT))?;
    if entry_size != MOD0_ELF64_SYMBOL_SIZE {
        return Err(Mod0Error::InvalidDynamicPointer(DT_SYMENT));
    }
    let relative = u64::from(index).checked_mul(entry_size)
        .and_then(|value| table.checked_add(value))
        .ok_or(Mod0Error::InvalidDynamicPointer(DT_SYMTAB))?;
    validate_range(relative, entry_size, image_size)
        .map_err(|_| Mod0Error::InvalidDynamicPointer(DT_SYMTAB))?;
    let address = module_base.checked_add(relative)
        .ok_or(Mod0Error::InvalidDynamicPointer(DT_SYMTAB))?;
    let mut bytes = [0u8; 24];
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;

    let name_offset = u32::from_le_bytes(bytes[0..4].try_into().map_err(|_| Mod0Error::InvalidSymbolEntry)?);
    let info = bytes[4];
    let other = bytes[5];
    let section_index = u16::from_le_bytes(bytes[6..8].try_into().map_err(|_| Mod0Error::InvalidSymbolEntry)?);
    let value = u64::from_le_bytes(bytes[8..16].try_into().map_err(|_| Mod0Error::InvalidSymbolEntry)?);
    let size = u64::from_le_bytes(bytes[16..24].try_into().map_err(|_| Mod0Error::InvalidSymbolEntry)?);
    let binding = info >> 4;
    let symbol_type = info & 0x0f;
    let visibility = other & 0x03;

    if binding > 2 || symbol_type > 6 || other & !0x03 != 0 {
        return Err(Mod0Error::InvalidSymbolEntry);
    }
    if section_index == SHN_UNDEF {
        if value != 0 || size != 0 {
            return Err(Mod0Error::InvalidSymbolEntry);
        }
    } else if section_index == SHN_COMMON {
        if value != 0 && !value.is_power_of_two() {
            return Err(Mod0Error::InvalidSymbolEntry);
        }
    } else if section_index != SHN_ABS {
        if section_index >= 0xff00 {
            return Err(Mod0Error::InvalidSymbolEntry);
        }
        let end = value.checked_add(size).ok_or(Mod0Error::InvalidSymbolEntry)?;
        if value >= image_size || end > image_size {
            return Err(Mod0Error::InvalidSymbolEntry);
        }
    }

    if index == 0 && (name_offset != 0 || info != 0 || other != 0 || section_index != 0 || value != 0 || size != 0) {
        return Err(Mod0Error::InvalidSymbolEntry);
    }

    Ok(Mod0Symbol {
        name_offset,
        binding,
        symbol_type,
        visibility,
        section_index,
        value,
        size,
    })
}

/// Read a symbol's NUL-terminated byte name from DT_STRTAB. Names are returned
/// as bytes because ELF string tables are not guaranteed to be UTF-8.
pub fn read_mod0_symbol_name(
    memory: &GuestMemory,
    module_base: u64,
    image_size: u64,
    metadata: &Mod0ImageMetadata,
    symbol: &Mod0Symbol,
) -> Result<Vec<u8>, Mod0Error> {
    let table = metadata.dynamic.string_table_offset.ok_or(Mod0Error::MissingStringTable)?;
    let table_size = metadata.dynamic.string_table_size.ok_or(Mod0Error::MissingStringTable)?;
    let offset = u64::from(symbol.name_offset);
    if offset >= table_size {
        return Err(Mod0Error::SymbolNameOutOfBounds);
    }
    let remaining = table_size - offset;
    let scan_len = remaining.min(MOD0_MAX_SYMBOL_NAME_BYTES as u64);
    let relative = table.checked_add(offset).ok_or(Mod0Error::InvalidStringTable)?;
    validate_range(relative, scan_len, image_size).map_err(|_| Mod0Error::InvalidStringTable)?;
    let address = module_base.checked_add(relative).ok_or(Mod0Error::InvalidStringTable)?;
    let capacity = usize::try_from(scan_len).map_err(|_| Mod0Error::InvalidStringTable)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(capacity).map_err(|_| Mod0Error::AllocationFailure)?;
    bytes.resize(capacity, 0);
    memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
    let end = bytes.iter().position(|byte| *byte == 0)
        .ok_or(Mod0Error::SymbolNameUnterminated)?;
    bytes.truncate(end);
    Ok(bytes)
}

/// Read one supported AArch64 Elf64_Rela record. This is metadata-only:
/// applying a relocation or resolving an imported symbol is later work.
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
        R_AARCH64_NONE | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT | R_AARCH64_JUMP_SLOT | R_AARCH64_RELATIVE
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

const MAX_MOD0_RELOCATIONS: usize = 131_072;

/// Report for the supported, symbol-free RELATIVE relocation pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mod0RelocationReport {
    /// Symbol-free R_AARCH64_RELATIVE entries applied from DT_RELA.
    pub relative_applied: usize,
    /// Implicit-addend relative entries expanded from DT_RELR.
    pub relr_applied: usize,
    pub no_op_entries: usize,
}

#[derive(Clone, Copy)]
struct PlannedRelocation {
    target_address: u64,
    original_value: u64,
    relocated_value: u64,
}

fn add_signed_to_base(base: u64, addend: i64) -> Result<u64, Mod0Error> {
    if addend >= 0 {
        base.checked_add(addend as u64)
            .ok_or(Mod0Error::RelocationArithmeticOverflow)
    } else {
        base.checked_sub(addend.unsigned_abs())
            .ok_or(Mod0Error::RelocationArithmeticOverflow)
    }
}

fn value_is_in_loaded_image(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    value: u64,
) -> bool {
    let Some(image_end) = loaded.module_base.checked_add(loaded.image_size) else {
        return false;
    };
    if value < loaded.module_base || value >= image_end {
        return false;
    }

    for kind in NsoSegmentKind::ALL {
        let segment = archive.segment(kind);
        let Some(start) = loaded.module_base.checked_add(segment.memory_offset) else {
            return false;
        };
        let Some(end) = start.checked_add(segment.memory_size) else {
            return false;
        };
        if value >= start && value < end {
            return true;
        }
    }

    let data = archive.segment(NsoSegmentKind::Data);
    let Some(data_start) = loaded.module_base.checked_add(data.memory_offset) else {
        return false;
    };
    let Some(data_end) = data_start.checked_add(data.memory_size) else {
        return false;
    };
    let Some(bss_end) = data_end.checked_add(archive.header().bss_size) else {
        return false;
    };
    value >= data_end && value < bss_end
}

fn is_writable_relocation_target(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    target_offset: u64,
) -> Result<bool, Mod0Error> {
    if target_offset & 7 != 0 {
        return Ok(false);
    }
    let data = archive.segment(NsoSegmentKind::Data);
    let data_end = data.memory_offset
        .checked_add(data.memory_size)
        .ok_or(Mod0Error::InvalidImageRange)?;
    let writable_end = data_end
        .checked_add(archive.header().bss_size)
        .ok_or(Mod0Error::InvalidImageRange)?;
    let target_end = target_offset
        .checked_add(8)
        .ok_or(Mod0Error::InvalidImageRange)?;
    Ok(target_offset >= data.memory_offset
        && target_end <= writable_end
        && target_end <= loaded.image_size)
}

fn build_relative_relocation_plan(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    memory: &GuestMemory,
    metadata: &Mod0ImageMetadata,
) -> Result<(Vec<PlannedRelocation>, usize, usize, usize), Mod0Error> {
    let rela_count_u64 = metadata
        .dynamic
        .relocation_table
        .map(Mod0RelocationTable::entry_count)
        .unwrap_or(0);
    let rela_count = usize::try_from(rela_count_u64)
        .map_err(|_| Mod0Error::TooManyRelocations)?;
    let relr_count = metadata.dynamic.relr_target_offsets.len();
    let total_entries = rela_count
        .checked_add(relr_count)
        .ok_or(Mod0Error::TooManyRelocations)?;
    if total_entries > MAX_MOD0_RELOCATIONS {
        return Err(Mod0Error::TooManyRelocations);
    }

    let mut plan = Vec::new();
    plan.try_reserve_exact(total_entries)
        .map_err(|_| Mod0Error::AllocationFailure)?;
    let mut seen = HashSet::new();
    seen.try_reserve(total_entries)
        .map_err(|_| Mod0Error::AllocationFailure)?;
    let mut no_op_entries = 0usize;

    if let Some(table) = metadata.dynamic.relocation_table {
        for index in 0..table.entry_count() {
            let relocation = read_mod0_relocation(
                memory,
                loaded.module_base,
                loaded.image_size,
                metadata,
                index,
            )?;
            match relocation.relocation_type {
                R_AARCH64_NONE => {
                    if relocation.symbol_index != 0 {
                        return Err(Mod0Error::SymbolRelocationUnsupported);
                    }
                    no_op_entries += 1;
                }
                R_AARCH64_RELATIVE => {
                    if relocation.symbol_index != 0 {
                        return Err(Mod0Error::RelativeRelocationHasSymbol);
                    }
                    if !is_writable_relocation_target(archive, loaded, relocation.offset)? {
                        return Err(Mod0Error::RelocationTargetOutsideWritableData);
                    }

                    let target_address = loaded.module_base
                        .checked_add(relocation.offset)
                        .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
                    if !seen.insert(target_address) {
                        return Err(Mod0Error::DuplicateRelocationTarget);
                    }

                    let relocated_value = add_signed_to_base(
                        loaded.module_base,
                        relocation.addend,
                    )?;
                    if !value_is_in_loaded_image(archive, loaded, relocated_value) {
                        return Err(Mod0Error::RelocationValueOutOfImage);
                    }

                    let original_value = memory.read_u64(target_address)
                        .map_err(Mod0Error::Memory)?;
                    plan.push(PlannedRelocation {
                        target_address,
                        original_value,
                        relocated_value,
                    });
                }
                other => return Err(Mod0Error::UnsupportedRelocationType(other)),
            }
        }
    }

    let mut relr_applied = 0usize;
    for target_offset in &metadata.dynamic.relr_target_offsets {
        if !is_writable_relocation_target(archive, loaded, *target_offset)? {
            return Err(Mod0Error::RelocationTargetOutsideWritableData);
        }

        let target_address = loaded.module_base
            .checked_add(*target_offset)
            .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
        if !seen.insert(target_address) {
            return Err(Mod0Error::DuplicateRelocationTarget);
        }

        // RELR stores an implicit image-relative addend at each decoded
        // target. Relocation is B + A, where B is the mapped module base.
        let original_value = memory.read_u64(target_address)
            .map_err(Mod0Error::Memory)?;
        let relocated_value = loaded.module_base
            .checked_add(original_value)
            .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
        if !value_is_in_loaded_image(archive, loaded, relocated_value) {
            return Err(Mod0Error::RelocationValueOutOfImage);
        }

        plan.push(PlannedRelocation {
            target_address,
            original_value,
            relocated_value,
        });
        relr_applied += 1;
    }

    Ok((plan, no_op_entries, rela_count - no_op_entries, relr_applied))
}

fn commit_relative_relocation_plan(
    memory: &mut GuestMemory,
    plan: &[PlannedRelocation],
) -> Result<(), Mod0Error> {
    for (index, relocation) in plan.iter().enumerate() {
        if let Err(error) = memory.write_u64(
            relocation.target_address,
            relocation.relocated_value,
        ) {
            for applied in plan[..index].iter().rev() {
                let _ = memory.write_u64(
                    applied.target_address,
                    applied.original_value,
                );
            }
            return Err(Mod0Error::Memory(error));
        }
    }
    Ok(())
}

/// Apply the supported AArch64 relative relocation records after NSO mapping.
/// The caller supplies the MOD0 image-relative offset discovered by a
/// format-aware startup locator. The complete relocation plan is validated
/// before guest memory changes; symbol-based relocations are rejected.
pub fn apply_mod0_relative_relocations(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    memory: &mut GuestMemory,
    mod0_offset: u64,
) -> Result<Mod0RelocationReport, Mod0Error> {
    if loaded.image_size == 0
        || loaded.module_base.checked_add(loaded.image_size).is_none()
    {
        return Err(Mod0Error::InvalidImageRange);
    }

    let metadata = parse_mod0_image(
        memory,
        loaded.module_base,
        loaded.image_size,
        mod0_offset,
    )?;

    let data = archive.segment(NsoSegmentKind::Data);
    let expected_bss_start = data.memory_offset
        .checked_add(data.memory_size)
        .ok_or(Mod0Error::InvalidImageRange)?;
    let expected_bss_end = expected_bss_start
        .checked_add(archive.header().bss_size)
        .ok_or(Mod0Error::InvalidImageRange)?;
    let bss_matches = if archive.header().bss_size == 0 {
        metadata.bss.is_empty()
    } else {
        metadata.bss.start == expected_bss_start
            && metadata.bss.end == expected_bss_end
    };
    if !bss_matches {
        return Err(Mod0Error::InvalidImageRange);
    }

    let data_start = data.memory_offset;
    let data_end = data_start.checked_add(data.memory_size)
        .ok_or(Mod0Error::InvalidImageRange)?;

    let mut relro_protection = None;
    if let Some(extensions) = metadata.extensions {
        if !extensions.got.is_empty()
            && (extensions.got.start < data_start || extensions.got.end > data_end)
        {
            return Err(Mod0Error::InvalidGotRange);
        }
        if !extensions.relro.is_empty() {
            if extensions.relro.start < data_start || extensions.relro.end > data_end {
                return Err(Mod0Error::InvalidRelroRange);
            }
            let address = loaded.module_base.checked_add(extensions.relro.start)
                .ok_or(Mod0Error::InvalidRelroRange)?;
            let size_u64 = extensions.relro.end.checked_sub(extensions.relro.start)
                .ok_or(Mod0Error::InvalidRelroRange)?;
            let size = usize::try_from(size_u64).map_err(|_| Mod0Error::InvalidRelroRange)?;
            if address % PAGE_SIZE as u64 != 0 || size % PAGE_SIZE != 0 {
                return Err(Mod0Error::UnalignedRelroRange);
            }
            relro_protection = Some((address, size));
        }
    }

    let (plan, no_op_entries, relative_applied, relr_applied) =
        build_relative_relocation_plan(archive, loaded, memory, &metadata)?;
    commit_relative_relocation_plan(memory, &plan)?;

    // RELRO becomes read-only and immutable only after every supported RELA
    // and RELR relocation has completed. protect_and_lock stages both pieces
    // of permission metadata atomically.
    if let Some((address, size)) = relro_protection {
        memory.protect_and_lock(address, size, Permissions::READ)
            .map_err(Mod0Error::Memory)?;
    }

    Ok(Mod0RelocationReport {
        relative_applied,
        relr_applied,
        no_op_entries,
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

    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn add_lny_extensions(
        image: &mut [u8],
        got: Mod0Range,
        relro: Mod0Range,
        lny2_version: Option<u32>,
        reserved: u32,
    ) {
        let mod0 = MOD0_OFFSET;
        put_u32(image, mod0 + 0x1c, LNY0_MAGIC);
        put_i32(image, mod0 + 0x20, (got.start as i32) - mod0 as i32);
        put_i32(image, mod0 + 0x24, (got.end as i32) - mod0 as i32);
        put_u32(image, mod0 + 0x28, LNY1_MAGIC);
        put_i32(image, mod0 + 0x2c, (relro.start as i32) - mod0 as i32);
        put_i32(image, mod0 + 0x30, (relro.end as i32) - mod0 as i32);
        if let Some(version) = lny2_version {
            put_u32(image, mod0 + 0x34, LNY2_MAGIC);
            put_u32(image, mod0 + 0x38, version);
            put_u32(image, mod0 + 0x3c, reserved);
        }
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
            (DT_HASH, 0x950),
            (DT_SYMTAB, 0x900),
            (DT_SYMENT, MOD0_ELF64_SYMBOL_SIZE),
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
        image[STRTAB_OFFSET + 0x20..STRTAB_OFFSET + 0x25].copy_from_slice(b"main\\0");
        image[STRTAB_OFFSET + 0x25..STRTAB_OFFSET + 0x29].copy_from_slice(b"data\\0");
        put_u64(&mut image, RELA_OFFSET, 0x2800);
        put_u64(&mut image, RELA_OFFSET + 8, u64::from(R_AARCH64_RELATIVE));
        put_i64(&mut image, RELA_OFFSET + 16, 0x1234);

        // Elf64_Sym[0] is the required all-zero null symbol.
        let dynsym = 0x900usize;
        put_u32(&mut image, dynsym + 24, 0x20);
        image[dynsym + 28] = 0x12; // STB_GLOBAL | STT_FUNC
        put_u16(&mut image, dynsym + 30, 1);
        put_u64(&mut image, dynsym + 32, 0x2800);
        put_u64(&mut image, dynsym + 40, 16);

        put_u32(&mut image, dynsym + 48, 0x25);
        image[dynsym + 52] = 0x11; // STB_GLOBAL | STT_OBJECT
        put_u16(&mut image, dynsym + 54, 1);
        put_u64(&mut image, dynsym + 56, 0x2900);
        put_u64(&mut image, dynsym + 64, 8);

        // SysV DT_HASH: one bucket, three symbols, chain 1 -> 2 -> 0.
        put_u32(&mut image, 0x950, 1);
        put_u32(&mut image, 0x954, 3);
        put_u32(&mut image, 0x958, 1);
        put_u32(&mut image, 0x95c, 0);
        put_u32(&mut image, 0x960, 2);
        put_u32(&mut image, 0x964, 0);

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
    fn parses_lny0_lny1_got_relro_and_optional_lny2_version() {
        let mut image = fixture();
        add_lny_extensions(
            &mut image,
            Mod0Range { start: 0x900, end: 0x980 },
            Mod0Range { start: 0x1000, end: 0x2000 },
            Some(LNY2_SUPPORTED_VERSION),
            0,
        );
        let memory = mapped(&image);
        let parsed = parse_mod0_image(
            &memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64,
        ).unwrap();
        let extensions = parsed.extensions.unwrap();
        assert_eq!(extensions.got, Mod0Range { start: 0x900, end: 0x980 });
        assert_eq!(extensions.relro, Mod0Range { start: 0x1000, end: 0x2000 });
        assert_eq!(extensions.version, Some(LNY2_SUPPORTED_VERSION));
    }

    #[test]
    fn accepts_lny0_lny1_without_optional_lny2() {
        let mut image = fixture();
        add_lny_extensions(
            &mut image,
            Mod0Range { start: 0x900, end: 0x980 },
            Mod0Range { start: 0x1000, end: 0x2000 },
            None,
            0,
        );
        let memory = mapped(&image);
        let parsed = parse_mod0_image(
            &memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64,
        ).unwrap();
        assert_eq!(parsed.extensions.unwrap().version, None);
    }

    #[test]
    fn rejects_incomplete_lny0_lny1_pair_and_unsupported_lny2() {
        let mut image = fixture();
        put_u32(&mut image, MOD0_OFFSET + 0x1c, LNY0_MAGIC);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidLnyLayout)
        );

        let mut image = fixture();
        add_lny_extensions(
            &mut image,
            Mod0Range { start: 0x900, end: 0x980 },
            Mod0Range { start: 0x1000, end: 0x2000 },
            Some(LNY2_SUPPORTED_VERSION + 1),
            0,
        );
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::UnsupportedLnyVersion)
        );

        let mut image = fixture();
        add_lny_extensions(
            &mut image,
            Mod0Range { start: 0x900, end: 0x980 },
            Mod0Range { start: 0x1000, end: 0x2000 },
            Some(LNY2_SUPPORTED_VERSION),
            1,
        );
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::UnsupportedLnyVersion)
        );
    }

    #[test]
    fn derives_bounded_symbol_count_from_sysv_hash_and_parses_elf64_symbols() {
        let memory = mapped(&fixture());
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();

        assert_eq!(parsed.dynamic.hash_table_offset, Some(0x950));
        assert_eq!(parsed.dynamic.symbol_count, Some(3));

        let main = read_mod0_symbol(&memory, BASE, IMAGE_SIZE as u64, &parsed, 1).unwrap();
        assert_eq!(main.name_offset, 0x20);
        assert_eq!(main.binding, 1);
        assert_eq!(main.symbol_type, 2);
        assert_eq!(main.visibility, 0);
        assert_eq!(main.section_index, 1);
        assert_eq!(main.value, 0x2800);
        assert_eq!(main.size, 16);
        assert_eq!(
            read_mod0_symbol_name(&memory, BASE, IMAGE_SIZE as u64, &parsed, &main).unwrap(),
            b"main"
        );

        let data = read_mod0_symbol(&memory, BASE, IMAGE_SIZE as u64, &parsed, 2).unwrap();
        assert_eq!(data.binding, 1);
        assert_eq!(data.symbol_type, 1);
        assert_eq!(data.value, 0x2900);
        assert_eq!(
            read_mod0_symbol_name(&memory, BASE, IMAGE_SIZE as u64, &parsed, &data).unwrap(),
            b"data"
        );
    }

    #[test]
    fn rejects_bad_sysv_hash_indices_and_symbol_table_names() {
        let mut image = fixture();
        put_u32(&mut image, 0x958, 3); // bucket index must be less than nchain
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::InvalidSysvHashTable)
        );

        let mut image = fixture();
        put_u32(&mut image, 0x900 + 24, 0xff); // st_name outside DT_STRTAB
        let memory = mapped(&image);
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        let symbol = read_mod0_symbol(&memory, BASE, IMAGE_SIZE as u64, &parsed, 1).unwrap();
        assert_eq!(
            read_mod0_symbol_name(&memory, BASE, IMAGE_SIZE as u64, &parsed, &symbol).err(),
            Some(Mod0Error::SymbolNameOutOfBounds)
        );
    }

    #[test]
    fn rejects_missing_sysv_hash_and_symbol_indices_outside_nchain() {
        let mut image = fixture();
        let dynamic = MOD0_OFFSET + DYNAMIC_OFFSET;
        // Replace DT_HASH with DT_NULL so the symbol table has no bounded count.
        put_dynamic(&mut image, dynamic + 5 * MOD0_DYNAMIC_ENTRY_SIZE, DT_NULL, 0);
        let memory = mapped(&image);
        assert_eq!(
            parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).err(),
            Some(Mod0Error::MissingSymbolHashTable)
        );

        let memory = mapped(&fixture());
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(
            read_mod0_symbol(&memory, BASE, IMAGE_SIZE as u64, &parsed, 3).err(),
            Some(Mod0Error::SymbolIndexOutOfRange)
        );
    }

    #[test]
    fn parses_mod0_dynamic_strings_and_relocation_metadata() {
        let memory = mapped(&fixture());
        let parsed = parse_mod0_image(&memory, BASE, IMAGE_SIZE as u64, MOD0_OFFSET as u64).unwrap();
        assert_eq!(parsed.header.dynamic_offset, DYNAMIC_OFFSET as i32);
        assert_eq!(parsed.bss, Mod0Range { start: 0x3100, end: 0x3900 });
        assert_eq!(parsed.eh_frame_header, Mod0Range { start: 0x4100, end: 0x4200 });
        assert_eq!(parsed.module_object_offset, Some(0x600));
        assert_eq!(parsed.dynamic.dynamic_entry_count, 13);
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
