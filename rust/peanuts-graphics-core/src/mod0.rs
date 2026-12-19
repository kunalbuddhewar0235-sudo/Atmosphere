//! Bounded MOD0 discovery and AArch64 relative relocation for NSO modules.
//!
//! Supports the Switch/libnx MOD0 layout, ELF64 DT_RELA and packed DT_RELR,
//! and only R_AARCH64_NONE / R_AARCH64_RELATIVE. Symbol-based relocations,
//! dynamic linking, import binding and RELRO permission changes remain
//! unsupported and are rejected or reported as pending protection.

use std::collections::HashSet;

use crate::{
    guest_memory::{GuestMemory, MemoryError},
    nso::{NsoArchive, NsoSegmentKind},
    nso_loader::LoadedNsoModule,
};

const MOD0_MAGIC: u32 = u32::from_le_bytes(*b"MOD0");
const LNY0_MAGIC: u32 = u32::from_le_bytes(*b"LNY0");
const LNY1_MAGIC: u32 = u32::from_le_bytes(*b"LNY1");
const LNY2_MAGIC: u32 = u32::from_le_bytes(*b"LNY2");

const MOD0_BASE_SIZE: u64 = 0x1c;
const MOD0_LNY_HEADER_SIZE: u64 = 0x34;
const MOD0_LNY2_SIZE: u64 = 0x40;

const MAX_DYNAMIC_ENTRIES: usize = 4096;
const MAX_RELOCATION_ENTRIES: usize = 1_000_000;
const DYNAMIC_ENTRY_SIZE: u64 = 16;
const RELA_ENTRY_SIZE: u64 = 24;
const RELR_ENTRY_SIZE: u64 = 8;

const DT_NULL: i64 = 0;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_RELRSZ: i64 = 35;
const DT_RELR: i64 = 36;
const DT_RELRENT: i64 = 37;

const R_AARCH64_NONE: u32 = 0;
const R_AARCH64_RELATIVE: u32 = 1027;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mod0Error {
    Memory(MemoryError),
    InvalidLoadedImage,
    MissingMod0,
    Mod0OutOfBounds,
    InvalidMod0Magic,
    InvalidRelativeOffset,
    InvalidBssRange,
    InvalidEhFrameRange,
    InvalidModuleObject,
    InvalidLnyExtensions,
    UnsupportedLny2Version,
    DynamicTableMissing,
    DynamicTableUnterminated,
    DynamicTableOutOfBounds,
    DuplicateDynamicTag(i64),
    IncompleteRelaTags,
    IncompleteRelrTags,
    InvalidRelocationEntrySize,
    RelocationTableOutOfBounds,
    TooManyRelocations,
    UnsupportedRelocation(u32),
    SymbolRelocationUnsupported,
    RelrBitmapWithoutBase,
    RelocationTargetUnaligned,
    RelocationTargetNotWritable,
    RelocationTargetDuplicate,
    RelocationValueOutOfImage,
    RelocationArithmeticOverflow,
}

impl From<MemoryError> for Mod0Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mod0Metadata {
    mod0_address: u64,
    dynamic_address: u64,
    bss_start: u64,
    bss_end: u64,
    eh_frame_hdr_start: u64,
    eh_frame_hdr_end: u64,
    module_object: Option<u64>,
    got_range: Option<(u64, u64)>,
    relro_range: Option<(u64, u64)>,
    has_lny2: bool,
}

impl Mod0Metadata {
    pub fn mod0_address(&self) -> u64 { self.mod0_address }
    pub fn dynamic_address(&self) -> u64 { self.dynamic_address }
    pub fn bss_range(&self) -> (u64, u64) { (self.bss_start, self.bss_end) }
    pub fn eh_frame_hdr_range(&self) -> (u64, u64) {
        (self.eh_frame_hdr_start, self.eh_frame_hdr_end)
    }
    pub fn module_object(&self) -> Option<u64> { self.module_object }
    pub fn got_range(&self) -> Option<(u64, u64)> { self.got_range }
    /// Present RELRO extent. This phase validates and reports the range;
    /// applying read-only/permission-lock attributes is a later memory phase.
    pub fn relro_range(&self) -> Option<(u64, u64)> { self.relro_range }
    pub fn has_lny2(&self) -> bool { self.has_lny2 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mod0RelocationReport {
    rela_applied: usize,
    relr_applied: usize,
    relro_range: Option<(u64, u64)>,
}

impl Mod0RelocationReport {
    pub fn rela_applied(&self) -> usize { self.rela_applied }
    pub fn relr_applied(&self) -> usize { self.relr_applied }
    pub fn total_applied(&self) -> usize { self.rela_applied + self.relr_applied }
    pub fn relro_range(&self) -> Option<(u64, u64)> { self.relro_range }
}

#[derive(Clone, Copy, Debug, Default)]
struct DynamicTags {
    rela: Option<u64>,
    relasz: Option<u64>,
    relaent: Option<u64>,
    relr: Option<u64>,
    relrsz: Option<u64>,
    relrent: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct RelocationWrite {
    address: u64,
    before: u64,
    after: u64,
    kind: RelocationKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelocationKind {
    Rela,
    Relr,
}

fn segment_range(
    archive: &NsoArchive<'_>,
    module_base: u64,
    kind: NsoSegmentKind,
) -> Result<(u64, u64), Mod0Error> {
    let segment = archive.segment(kind);
    let start = module_base.checked_add(segment.memory_offset)
        .ok_or(Mod0Error::InvalidLoadedImage)?;
    let end = start.checked_add(segment.memory_size)
        .ok_or(Mod0Error::InvalidLoadedImage)?;
    Ok((start, end))
}

fn range_contains(range: (u64, u64), address: u64, size: u64) -> bool {
    address >= range.0
        && address <= range.1
        && size <= range.1.saturating_sub(address)
}

fn readable_image_range(
    archive: &NsoArchive<'_>,
    module_base: u64,
    address: u64,
    size: u64,
) -> Result<bool, Mod0Error> {
    Ok(
        range_contains(segment_range(archive, module_base, NsoSegmentKind::Rodata)?, address, size)
            || range_contains(segment_range(archive, module_base, NsoSegmentKind::Data)?, address, size),
    )
}

fn image_contains_address(
    archive: &NsoArchive<'_>,
    module_base: u64,
    address: u64,
) -> Result<bool, Mod0Error> {
    for kind in NsoSegmentKind::ALL {
        if range_contains(segment_range(archive, module_base, kind)?, address, 1) {
            return Ok(true);
        }
    }

    let data_range = segment_range(archive, module_base, NsoSegmentKind::Data)?;
    let bss_end = data_range.1.checked_add(archive.header().bss_size)
        .ok_or(Mod0Error::InvalidLoadedImage)?;
    Ok(archive.header().bss_size != 0 && address >= data_range.1 && address < bss_end)
}

fn writable_image_range(
    archive: &NsoArchive<'_>,
    module_base: u64,
    address: u64,
    size: u64,
) -> Result<bool, Mod0Error> {
    let data = segment_range(archive, module_base, NsoSegmentKind::Data)?;
    let data_end_with_bss = data.1.checked_add(archive.header().bss_size)
        .ok_or(Mod0Error::InvalidLoadedImage)?;
    Ok(range_contains((data.0, data_end_with_bss), address, size))
}

fn resolve_signed_offset(base: u64, offset: i32) -> Result<u64, Mod0Error> {
    if offset >= 0 {
        base.checked_add(offset as u64).ok_or(Mod0Error::InvalidRelativeOffset)
    } else {
        base.checked_sub(u64::from(offset.unsigned_abs())).ok_or(Mod0Error::InvalidRelativeOffset)
    }
}

fn read_u32_execute(memory: &GuestMemory, address: u64) -> Result<u32, Mod0Error> {
    memory.fetch_u32(address).map_err(Mod0Error::Memory)
}

fn read_i32_mod0(
    memory: &GuestMemory,
    mod0_address: u64,
    field_offset: u64,
) -> Result<i32, Mod0Error> {
    let address = mod0_address.checked_add(field_offset)
        .ok_or(Mod0Error::Mod0OutOfBounds)?;
    Ok(read_u32_execute(memory, address)? as i32)
}

fn read_u64_readable(memory: &GuestMemory, address: u64) -> Result<u64, Mod0Error> {
    memory.read_u64(address).map_err(Mod0Error::Memory)
}

/// Locate MOD0 through the 32-bit image-relative word at .text + 4.
/// All MOD0 signed offsets are resolved relative to the MOD0 header itself.
pub fn parse_mod0_metadata(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    memory: &GuestMemory,
) -> Result<Mod0Metadata, Mod0Error> {
    if loaded.text_address != loaded.module_base
        || archive.segment(NsoSegmentKind::Text).memory_offset != 0
        || archive.segment(NsoSegmentKind::Text).memory_size < MOD0_BASE_SIZE
    {
        return Err(Mod0Error::InvalidLoadedImage);
    }

    let text_range = segment_range(archive, loaded.module_base, NsoSegmentKind::Text)?;
    let pointer_word_address = loaded.text_address.checked_add(4)
        .ok_or(Mod0Error::Mod0OutOfBounds)?;
    let mod0_offset = u64::from(read_u32_execute(memory, pointer_word_address)?);
    let text_size = archive.segment(NsoSegmentKind::Text).memory_size;
    if mod0_offset < 8 || mod0_offset > text_size || MOD0_BASE_SIZE > text_size - mod0_offset {
        return Err(Mod0Error::MissingMod0);
    }

    let mod0_address = loaded.text_address.checked_add(mod0_offset)
        .ok_or(Mod0Error::Mod0OutOfBounds)?;
    if !range_contains(text_range, mod0_address, MOD0_BASE_SIZE) {
        return Err(Mod0Error::Mod0OutOfBounds);
    }
    if read_u32_execute(memory, mod0_address)? != MOD0_MAGIC {
        return Err(Mod0Error::InvalidMod0Magic);
    }

    let dynamic_offset = read_i32_mod0(memory, mod0_address, 0x04)?;
    let bss_start_offset = read_i32_mod0(memory, mod0_address, 0x08)?;
    let bss_end_offset = read_i32_mod0(memory, mod0_address, 0x0c)?;
    let eh_start_offset = read_i32_mod0(memory, mod0_address, 0x10)?;
    let eh_end_offset = read_i32_mod0(memory, mod0_address, 0x14)?;
    let module_object_offset = read_i32_mod0(memory, mod0_address, 0x18)?;

    let dynamic_address = resolve_signed_offset(mod0_address, dynamic_offset)?;
    let bss_start = resolve_signed_offset(mod0_address, bss_start_offset)?;
    let bss_end = resolve_signed_offset(mod0_address, bss_end_offset)?;
    let eh_frame_hdr_start = resolve_signed_offset(mod0_address, eh_start_offset)?;
    let eh_frame_hdr_end = resolve_signed_offset(mod0_address, eh_end_offset)?;

    let data_range = segment_range(archive, loaded.module_base, NsoSegmentKind::Data)?;
    let expected_bss_end = data_range.1.checked_add(archive.header().bss_size)
        .ok_or(Mod0Error::InvalidBssRange)?;
    if bss_end < bss_start
        || (archive.header().bss_size != 0
            && (bss_start != data_range.1 || bss_end != expected_bss_end))
        || (archive.header().bss_size == 0 && bss_start != bss_end)
    {
        return Err(Mod0Error::InvalidBssRange);
    }

    let rodata_range = segment_range(archive, loaded.module_base, NsoSegmentKind::Rodata)?;
    if eh_frame_hdr_start != eh_frame_hdr_end
        && (eh_frame_hdr_end < eh_frame_hdr_start
            || !range_contains(rodata_range, eh_frame_hdr_start, eh_frame_hdr_end - eh_frame_hdr_start))
    {
        return Err(Mod0Error::InvalidEhFrameRange);
    }

    let module_object = if module_object_offset == 0 {
        None
    } else {
        let address = resolve_signed_offset(mod0_address, module_object_offset)?;
        if !image_contains_address(archive, loaded.module_base, address)? {
            return Err(Mod0Error::InvalidModuleObject);
        }
        Some(address)
    };

    let extension_available = text_size - mod0_offset >= MOD0_LNY_HEADER_SIZE;
    let (got_range, relro_range, has_lny2) = if extension_available {
        let lny0 = read_u32_execute(memory, mod0_address + 0x1c)?;
        let lny1 = read_u32_execute(memory, mod0_address + 0x28)?;
        if lny0 == 0 && lny1 == 0 {
            (None, None, false)
        } else if lny0 != LNY0_MAGIC || lny1 != LNY1_MAGIC {
            return Err(Mod0Error::InvalidLnyExtensions);
        } else {
            let got_start = resolve_signed_offset(
                mod0_address,
                read_i32_mod0(memory, mod0_address, 0x20)?,
            )?;
            let got_end = resolve_signed_offset(
                mod0_address,
                read_i32_mod0(memory, mod0_address, 0x24)?,
            )?;
            let relro_start = resolve_signed_offset(
                mod0_address,
                read_i32_mod0(memory, mod0_address, 0x2c)?,
            )?;
            let relro_end = resolve_signed_offset(
                mod0_address,
                read_i32_mod0(memory, mod0_address, 0x30)?,
            )?;
            let writable = (
                data_range.0,
                data_range.1.checked_add(archive.header().bss_size)
                    .ok_or(Mod0Error::InvalidLnyExtensions)?,
            );
            if got_end < got_start
                || relro_end < relro_start
                || !range_contains(writable, got_start, got_end - got_start)
                || !range_contains(writable, relro_start, relro_end - relro_start)
            {
                return Err(Mod0Error::InvalidLnyExtensions);
            }

            let lny2_available = text_size - mod0_offset >= MOD0_LNY2_SIZE;
            let lny2_magic = if lny2_available {
                read_u32_execute(memory, mod0_address + 0x34)?
            } else {
                0
            };
            let has_lny2 = if lny2_magic == LNY2_MAGIC {
                read_u32_execute(memory, mod0_address + 0x38)? == 1
                    && read_u32_execute(memory, mod0_address + 0x3c)? == 0
            } else {
                false
            };
            if lny2_magic == LNY2_MAGIC && !has_lny2 {
                return Err(Mod0Error::UnsupportedLny2Version);
            }
            (Some((got_start, got_end)), Some((relro_start, relro_end)), has_lny2)
        }
    } else {
        (None, None, false)
    };

    if !range_contains(data_range, dynamic_address, DYNAMIC_ENTRY_SIZE) {
        return Err(Mod0Error::DynamicTableMissing);
    }

    Ok(Mod0Metadata {
        mod0_address,
        dynamic_address,
        bss_start,
        bss_end,
        eh_frame_hdr_start,
        eh_frame_hdr_end,
        module_object,
        got_range,
        relro_range,
        has_lny2,
    })
}

fn set_dynamic_tag(tags: &mut DynamicTags, tag: i64, value: u64) -> Result<(), Mod0Error> {
    let slot = match tag {
        DT_RELA => &mut tags.rela,
        DT_RELASZ => &mut tags.relasz,
        DT_RELAENT => &mut tags.relaent,
        DT_RELR => &mut tags.relr,
        DT_RELRSZ => &mut tags.relrsz,
        DT_RELRENT => &mut tags.relrent,
        _ => return Ok(()),
    };
    if slot.replace(value).is_some() {
        return Err(Mod0Error::DuplicateDynamicTag(tag));
    }
    Ok(())
}

fn parse_dynamic_tags(
    archive: &NsoArchive<'_>,
    module_base: u64,
    metadata: Mod0Metadata,
    memory: &GuestMemory,
) -> Result<DynamicTags, Mod0Error> {
    let data_range = segment_range(archive, module_base, NsoSegmentKind::Data)?;
    if !range_contains(data_range, metadata.dynamic_address, DYNAMIC_ENTRY_SIZE) {
        return Err(Mod0Error::DynamicTableMissing);
    }

    let mut tags = DynamicTags::default();
    for index in 0..MAX_DYNAMIC_ENTRIES {
        let offset = (index as u64).checked_mul(DYNAMIC_ENTRY_SIZE)
            .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
        let address = metadata.dynamic_address.checked_add(offset)
            .ok_or(Mod0Error::DynamicTableOutOfBounds)?;
        if !range_contains(data_range, address, DYNAMIC_ENTRY_SIZE) {
            return Err(Mod0Error::DynamicTableOutOfBounds);
        }
        let tag = read_u64_readable(memory, address)? as i64;
        let value = read_u64_readable(
            memory,
            address.checked_add(8).ok_or(Mod0Error::DynamicTableOutOfBounds)?,
        )?;
        if tag == DT_NULL {
            return Ok(tags);
        }
        set_dynamic_tag(&mut tags, tag, value)?;
    }
    Err(Mod0Error::DynamicTableUnterminated)
}

fn table_address(
    archive: &NsoArchive<'_>,
    module_base: u64,
    offset: u64,
    size: u64,
) -> Result<u64, Mod0Error> {
    let address = module_base.checked_add(offset)
        .ok_or(Mod0Error::RelocationTableOutOfBounds)?;
    if address & 7 != 0 || !readable_image_range(archive, module_base, address, size)? {
        return Err(Mod0Error::RelocationTableOutOfBounds);
    }
    Ok(address)
}

fn relocation_target_address(
    archive: &NsoArchive<'_>,
    module_base: u64,
    target_offset: u64,
) -> Result<u64, Mod0Error> {
    let address = module_base.checked_add(target_offset)
        .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
    if address & 7 != 0 {
        return Err(Mod0Error::RelocationTargetUnaligned);
    }
    if !writable_image_range(archive, module_base, address, 8)? {
        return Err(Mod0Error::RelocationTargetNotWritable);
    }
    Ok(address)
}

fn relocation_value(
    archive: &NsoArchive<'_>,
    module_base: u64,
    addend: i128,
) -> Result<u64, Mod0Error> {
    let value = (module_base as i128).checked_add(addend)
        .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
    if value < 0 || value > u64::MAX as i128 {
        return Err(Mod0Error::RelocationArithmeticOverflow);
    }
    let value = value as u64;
    if !image_contains_address(archive, module_base, value)? {
        return Err(Mod0Error::RelocationValueOutOfImage);
    }
    Ok(value)
}

fn add_relocation(
    archive: &NsoArchive<'_>,
    module_base: u64,
    memory: &GuestMemory,
    seen: &mut HashSet<u64>,
    plan: &mut Vec<RelocationWrite>,
    target_offset: u64,
    addend: i128,
    kind: RelocationKind,
) -> Result<(), Mod0Error> {
    if plan.len() >= MAX_RELOCATION_ENTRIES {
        return Err(Mod0Error::TooManyRelocations);
    }
    let address = relocation_target_address(archive, module_base, target_offset)?;
    if seen.contains(&address) {
        return Err(Mod0Error::RelocationTargetDuplicate);
    }
    if plan.len() >= MAX_RELOCATION_ENTRIES {
        return Err(Mod0Error::TooManyRelocations);
    }
    plan.try_reserve(1).map_err(|_| Mod0Error::TooManyRelocations)?;
    seen.try_reserve(1).map_err(|_| Mod0Error::TooManyRelocations)?;
    let before = read_u64_readable(memory, address)?;
    let after = relocation_value(archive, module_base, addend)?;
    seen.insert(address);
    plan.push(RelocationWrite { address, before, after, kind });
    Ok(())
}

fn build_relocation_plan(
    archive: &NsoArchive<'_>,
    module_base: u64,
    memory: &GuestMemory,
    tags: DynamicTags,
) -> Result<Vec<RelocationWrite>, Mod0Error> {
    let rela_tags_any = tags.rela.is_some() || tags.relasz.is_some() || tags.relaent.is_some();
    let relr_tags_any = tags.relr.is_some() || tags.relrsz.is_some() || tags.relrent.is_some();
    let rela_size = tags.relasz.unwrap_or(0);
    let relr_size = tags.relrsz.unwrap_or(0);

    if rela_tags_any && (tags.rela.is_none() || tags.relasz.is_none()
        || tags.relaent != Some(RELA_ENTRY_SIZE))
    {
        return Err(Mod0Error::IncompleteRelaTags);
    }
    if relr_tags_any && (tags.relr.is_none() || tags.relrsz.is_none()
        || tags.relrent != Some(RELR_ENTRY_SIZE))
    {
        return Err(Mod0Error::IncompleteRelrTags);
    }
    if rela_size % RELA_ENTRY_SIZE != 0 || relr_size % RELR_ENTRY_SIZE != 0 {
        return Err(Mod0Error::InvalidRelocationEntrySize);
    }

    let rela_count = usize::try_from(rela_size / RELA_ENTRY_SIZE)
        .map_err(|_| Mod0Error::TooManyRelocations)?;
    let relr_count = usize::try_from(relr_size / RELR_ENTRY_SIZE)
        .map_err(|_| Mod0Error::TooManyRelocations)?;
    // Reserve a bounded baseline only. A RELR word can contain no set
    // bits, so multiplying each word by 63 would reject valid sparse tables.
    // Each actual relocation grows both collections fallibly in add_relocation.
    let baseline = rela_count.checked_add(relr_count)
        .ok_or(Mod0Error::TooManyRelocations)?;
    if baseline > MAX_RELOCATION_ENTRIES {
        return Err(Mod0Error::TooManyRelocations);
    }

    let mut plan = Vec::new();
    plan.try_reserve_exact(baseline).map_err(|_| Mod0Error::TooManyRelocations)?;
    let mut seen = HashSet::new();
    seen.try_reserve(baseline).map_err(|_| Mod0Error::TooManyRelocations)?;

    if rela_size != 0 {
        let rela_base = table_address(
            archive,
            module_base,
            tags.rela.ok_or(Mod0Error::IncompleteRelaTags)?,
            rela_size,
        )?;
        for index in 0..rela_count {
            let address = rela_base.checked_add((index as u64) * RELA_ENTRY_SIZE)
                .ok_or(Mod0Error::RelocationTableOutOfBounds)?;
            let mut bytes = [0u8; RELA_ENTRY_SIZE as usize];
            memory.read(address, &mut bytes).map_err(Mod0Error::Memory)?;
            let target_offset = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
            let info = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
            let addend = i64::from_le_bytes(bytes[16..24].try_into().unwrap());
            let relocation_type = info as u32;
            let symbol_index = (info >> 32) as u32;
            match relocation_type {
                R_AARCH64_NONE => {
                    if symbol_index != 0 {
                        return Err(Mod0Error::SymbolRelocationUnsupported);
                    }
                }
                R_AARCH64_RELATIVE => {
                    if symbol_index != 0 {
                        return Err(Mod0Error::SymbolRelocationUnsupported);
                    }
                    add_relocation(
                        archive, module_base, memory, &mut seen, &mut plan,
                        target_offset, i128::from(addend), RelocationKind::Rela,
                    )?;
                }
                other => return Err(Mod0Error::UnsupportedRelocation(other)),
            }
        }
    }

    if relr_size != 0 {
        let relr_base = table_address(
            archive,
            module_base,
            tags.relr.ok_or(Mod0Error::IncompleteRelrTags)?,
            relr_size,
        )?;
        let mut next_target = None::<u64>;
        for index in 0..relr_count {
            let address = relr_base.checked_add((index as u64) * RELR_ENTRY_SIZE)
                .ok_or(Mod0Error::RelocationTableOutOfBounds)?;
            let entry = read_u64_readable(memory, address)?;
            if entry & 1 == 0 {
                let target_address = relocation_target_address(archive, module_base, entry)?;
                let old_value = read_u64_readable(memory, target_address)?;
                add_relocation(
                    archive, module_base, memory, &mut seen, &mut plan,
                    entry, i128::from(old_value), RelocationKind::Relr,
                )?;
                next_target = Some(entry.checked_add(RELR_ENTRY_SIZE)
                    .ok_or(Mod0Error::RelocationArithmeticOverflow)?);
            } else {
                let mut cursor = next_target.ok_or(Mod0Error::RelrBitmapWithoutBase)?;
                let bitmap = entry >> 1;
                for bit in 0..63u32 {
                    if bitmap & (1u64 << bit) == 0 {
                        continue;
                    }
                    let target = cursor.checked_add(u64::from(bit) * RELR_ENTRY_SIZE)
                        .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
                    let target_address = relocation_target_address(archive, module_base, target)?;
                    let old_value = read_u64_readable(memory, target_address)?;
                    add_relocation(
                        archive, module_base, memory, &mut seen, &mut plan,
                        target, i128::from(old_value), RelocationKind::Relr,
                    )?;
                }
                cursor = cursor.checked_add(63 * RELR_ENTRY_SIZE)
                    .ok_or(Mod0Error::RelocationArithmeticOverflow)?;
                next_target = Some(cursor);
            }
        }
    }

    Ok(plan)
}

fn commit_relocation_plan(
    memory: &mut GuestMemory,
    plan: &[RelocationWrite],
) -> Result<(), Mod0Error> {
    for (index, relocation) in plan.iter().enumerate() {
        if let Err(error) = memory.write_u64(relocation.address, relocation.after) {
            for applied in plan[..index].iter().rev() {
                let _ = memory.write_u64(applied.address, applied.before);
            }
            return Err(Mod0Error::Memory(error));
        }
    }
    Ok(())
}

/// Parse MOD0 and apply all supported relative relocations. The caller must
/// already have mapped the validated NSO segments into memory. The complete
/// relocation plan is checked before guest bytes are mutated.
pub fn apply_mod0_relative_relocations(
    archive: &NsoArchive<'_>,
    loaded: &LoadedNsoModule,
    memory: &mut GuestMemory,
) -> Result<Mod0RelocationReport, Mod0Error> {
    let metadata = parse_mod0_metadata(archive, loaded, memory)?;
    let tags = parse_dynamic_tags(archive, loaded.module_base, metadata, memory)?;
    let plan = build_relocation_plan(archive, loaded.module_base, memory, tags)?;
    commit_relocation_plan(memory, &plan)?;

    let rela_applied = plan.iter().filter(|entry| entry.kind == RelocationKind::Rela).count();
    let relr_applied = plan.iter().filter(|entry| entry.kind == RelocationKind::Relr).count();
    Ok(Mod0RelocationReport {
        rela_applied,
        relr_applied,
        relro_range: metadata.relro_range,
    })
}

pub fn abi_self_check() -> bool {
    MOD0_MAGIC == 0x3044_4f4d
        && LNY0_MAGIC == 0x3059_4e4c
        && LNY1_MAGIC == 0x3159_4e4c
        && LNY2_MAGIC == 0x3259_4e4c
        && MAX_DYNAMIC_ENTRIES == 4096
        && MAX_RELOCATION_ENTRIES == 1_000_000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nso::NsoArchive,
        nso_loader::{load_nso_module_with_mod0_relocations, NsoLoadError},
        package::SliceSource,
    };

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn make_fixture() -> Vec<u8> {
        const TEXT_FILE: usize = 0x100;
        const TEXT_SIZE: usize = 0xc0;
        const RODATA_FILE: usize = TEXT_FILE + TEXT_SIZE;
        const RODATA_SIZE: usize = 0x200;
        const DATA_FILE: usize = RODATA_FILE + RODATA_SIZE;
        const DATA_SIZE: usize = 0x400;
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

        let text = TEXT_FILE;
        put32(&mut bytes, text, 0x1400_0020);
        put32(&mut bytes, text + 4, 0x80);
        let mod0 = text + 0x80;
        put32(&mut bytes, mod0, MOD0_MAGIC);
        put32(&mut bytes, mod0 + 4, 0x2000 - 0x80);
        put32(&mut bytes, mod0 + 8, 0x2400 - 0x80);
        put32(&mut bytes, mod0 + 12, 0x2500 - 0x80);
        put32(&mut bytes, mod0 + 16, 0x1100 - 0x80);
        put32(&mut bytes, mod0 + 20, 0x1120 - 0x80);
        put32(&mut bytes, mod0 + 24, 0);
        put32(&mut bytes, mod0 + 28, LNY0_MAGIC);
        put32(&mut bytes, mod0 + 32, 0x2180 - 0x80);
        put32(&mut bytes, mod0 + 36, 0x21a0 - 0x80);
        put32(&mut bytes, mod0 + 40, LNY1_MAGIC);
        put32(&mut bytes, mod0 + 44, 0x2180 - 0x80);
        put32(&mut bytes, mod0 + 48, 0x2200 - 0x80);
        put32(&mut bytes, mod0 + 52, LNY2_MAGIC);
        put32(&mut bytes, mod0 + 56, 1);
        put32(&mut bytes, mod0 + 60, 0);

        let data = DATA_FILE;
        let dynamic_entries: [(u64, u64); 7] = [
            (DT_RELA as u64, 0x2080),
            (DT_RELASZ as u64, RELA_ENTRY_SIZE),
            (DT_RELAENT as u64, RELA_ENTRY_SIZE),
            (DT_RELR as u64, 0x20a0),
            (DT_RELRSZ as u64, 16),
            (DT_RELRENT as u64, RELR_ENTRY_SIZE),
            (DT_NULL as u64, 0),
        ];
        for (index, (tag, value)) in dynamic_entries.iter().enumerate() {
            put64(&mut bytes, data + index * 16, *tag);
            put64(&mut bytes, data + index * 16 + 8, *value);
        }

        put64(&mut bytes, data + 0x80, 0x2100);
        put64(&mut bytes, data + 0x88, u64::from(R_AARCH64_RELATIVE));
        put64(&mut bytes, data + 0x90, 0x1010);
        put64(&mut bytes, data + 0xa0, 0x2108);
        put64(&mut bytes, data + 0xa8, 0x03);
        put64(&mut bytes, data + 0x108, 0x1020);
        put64(&mut bytes, data + 0x110, 0x1030);
        bytes
    }

    #[test]
    fn finds_mod0_and_applies_rela_and_relr_relative_relocations() {
        let bytes = make_fixture();
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        let (loaded, report) =
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0600_0000).unwrap();

        assert_eq!(report.rela_applied(), 1);
        assert_eq!(report.relr_applied(), 2);
        assert_eq!(report.total_applied(), 3);
        assert_eq!(report.relro_range(), Some((0x0600_2180, 0x0600_2200)));
        assert_eq!(memory.read_u64(0x0600_2100).unwrap(), 0x0600_1010);
        assert_eq!(memory.read_u64(0x0600_2108).unwrap(), 0x0600_1020);
        assert_eq!(memory.read_u64(0x0600_2110).unwrap(), 0x0600_1030);
        assert_eq!(loaded.module_base, 0x0600_0000);
    }

    #[test]
    fn unsupported_relocation_rolls_back_every_new_nso_mapping() {
        let mut bytes = make_fixture();
        put64(&mut bytes, 0x3c0 + 0x88, u64::from(1025u32));
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0610_0000),
            Err(NsoLoadError::Mod0(Mod0Error::UnsupportedRelocation(1025)))
        ));
        assert!(memory.is_empty());
        assert_eq!(memory.mapped_bytes(), 0);
        assert_eq!(memory.committed_bytes(), 0);
    }

    #[test]
    fn rejects_out_of_image_relocation_value_without_partial_writes() {
        let mut bytes = make_fixture();
        put64(&mut bytes, 0x3c0 + 0x90, i64::MAX as u64);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0620_0000),
            Err(NsoLoadError::Mod0(Mod0Error::RelocationValueOutOfImage))
        ));
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_relocation_targets_outside_writable_data() {
        let mut bytes = make_fixture();
        put64(&mut bytes, 0x3c0 + 0x80, 0x1000);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0630_0000),
            Err(NsoLoadError::Mod0(Mod0Error::RelocationTargetNotWritable))
        ));
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_duplicate_relocation_targets() {
        let mut bytes = make_fixture();
        put64(&mut bytes, 0x3c0 + 0xa0, 0x2100);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0640_0000),
            Err(NsoLoadError::Mod0(Mod0Error::RelocationTargetDuplicate))
        ));
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_unterminated_dynamic_table() {
        let mut bytes = make_fixture();
        let data_file = 0x3c0;
        // Erase the terminator and fill the remaining dynamic-section
        // tail with nonzero entries so no accidental DT_NULL is encountered.
        bytes[data_file + 0x60..data_file + DATA_SIZE].fill(0x5a);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert!(matches!(
            load_nso_module_with_mod0_relocations(&archive, &mut memory, 0x0650_0000),
            Err(NsoLoadError::Mod0(Mod0Error::DynamicTableOutOfBounds))
        ));
        assert!(memory.is_empty());
    }
}
