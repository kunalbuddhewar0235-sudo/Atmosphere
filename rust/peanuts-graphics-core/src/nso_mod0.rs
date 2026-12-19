//! Bounded Nintendo Switch NSO MOD0 discovery and relative-range validation.
//!
//! The NSO text prefix stores the MOD0 header offset at text+4. MOD0's six
//! base fields are signed 32-bit offsets relative to the MOD0 header itself.
//! This module converts those into NSO image-relative offsets and validates
//! the referenced ranges against text, rodata, data and BSS.
//!
//! It does not parse DT entries or apply relocations. Version-specific words
//! after the 0x1c-byte base header are left for a later versioned parser.

use crate::{
    nso::{NsoArchive, NsoError, NsoSegmentKind, NSO_MAX_DECOMPRESSED_SEGMENT_SIZE},
    package::{ReadAt, SourceReadError},
};

pub const MOD0_BASE_HEADER_SIZE: usize = 0x1c;
pub const MOD0_TEXT_LOCATION_FIELD_OFFSET: usize = 4;
pub const MOD0_DYNAMIC_ENTRY_MINIMUM_SIZE: u64 = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsoMod0Error {
    Nso(NsoError),
    SourceRead(SourceReadError),
    TextPrefixTooSmall,
    InvalidMod0Offset,
    InvalidMod0Magic,
    RelativeOffsetOverflow,
    DynamicRangeOutsideImage,
    InvalidBssRange,
    ExceptionRangeOutsideImage,
    ModuleObjectOutsideImage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NsoMod0Metadata {
    /// MOD0 location relative to the NSO image/module base.
    pub mod0_image_offset: u64,
    /// Dynamic table location relative to the NSO image/module base.
    pub dynamic_image_offset: u64,
    /// BSS range relative to the NSO image/module base.
    pub bss_start_image_offset: u64,
    pub bss_end_image_offset: u64,
    /// Exception-frame-header range; equal offsets mean absent.
    pub exception_info_start_image_offset: u64,
    pub exception_info_end_image_offset: u64,
    /// Runtime module-object location; zero means no slot was declared.
    pub module_object_image_offset: u64,
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, NsoMod0Error> {
    let end = offset.checked_add(4).ok_or(NsoMod0Error::TextPrefixTooSmall)?;
    let raw = bytes.get(offset..end).ok_or(NsoMod0Error::TextPrefixTooSmall)?;
    Ok(u32::from_le_bytes(
        raw.try_into().map_err(|_| NsoMod0Error::TextPrefixTooSmall)?
    ))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, NsoMod0Error> {
    Ok(read_u32(bytes, offset)? as i32)
}

fn add_relative(base: u64, relative: i32) -> Result<u64, NsoMod0Error> {
    if relative >= 0 {
        base.checked_add(relative as u64)
            .ok_or(NsoMod0Error::RelativeOffsetOverflow)
    } else {
        base.checked_sub(relative.unsigned_abs() as u64)
            .ok_or(NsoMod0Error::RelativeOffsetOverflow)
    }
}

fn range_in_segment(archive: &NsoArchive<'_>, start: u64, size: u64) -> bool {
    NsoSegmentKind::ALL.iter().any(|kind| {
        let segment = archive.segment(*kind);
        let Some(end) = segment.memory_offset.checked_add(segment.memory_size) else {
            return false;
        };
        start >= segment.memory_offset
            && start <= end
            && size <= end.saturating_sub(start)
    })
}

fn read_text_range(
    archive: &NsoArchive<'_>,
    offset: u64,
    output: &mut [u8],
) -> Result<(), NsoMod0Error> {
    let segment = archive.segment(NsoSegmentKind::Text);
    let output_len = u64::try_from(output.len()).map_err(|_| NsoMod0Error::InvalidMod0Offset)?;
    if offset > segment.memory_size || output_len > segment.memory_size - offset {
        return Err(NsoMod0Error::InvalidMod0Offset);
    }

    if segment.compressed {
        let decoded = archive
            .decompress_lz4_segment(
                NsoSegmentKind::Text,
                segment.memory_size.min(NSO_MAX_DECOMPRESSED_SEGMENT_SIZE),
            )
            .map_err(NsoMod0Error::Nso)?;
        let start = usize::try_from(offset).map_err(|_| NsoMod0Error::InvalidMod0Offset)?;
        let end = start.checked_add(output.len()).ok_or(NsoMod0Error::InvalidMod0Offset)?;
        let bytes = decoded.get(start..end).ok_or(NsoMod0Error::InvalidMod0Offset)?;
        output.copy_from_slice(bytes);
    } else {
        let source = archive
            .uncompressed_segment_source(NsoSegmentKind::Text)
            .map_err(NsoMod0Error::Nso)?;
        source.read_at(offset, output).map_err(NsoMod0Error::SourceRead)?;
    }
    Ok(())
}

/// Discover and validate the base MOD0 header in the NSO text segment.
///
/// The parser accepts the legacy 0x1c-byte base structure. It validates the
/// dynamic pointer, BSS range, optional exception-info range and module-object
/// pointer against the NSO image. Later extension words are not interpreted.
pub fn parse_nso_mod0(
    archive: &NsoArchive<'_>,
) -> Result<NsoMod0Metadata, NsoMod0Error> {
    let text = archive.segment(NsoSegmentKind::Text);
    if text.memory_size < 8 {
        return Err(NsoMod0Error::TextPrefixTooSmall);
    }

    let mut location = [0u8; 8];
    read_text_range(archive, 0, &mut location)?;
    let mod0_text_offset =
        u64::from(read_u32(&location, MOD0_TEXT_LOCATION_FIELD_OFFSET)?);
    let header_end = mod0_text_offset
        .checked_add(MOD0_BASE_HEADER_SIZE as u64)
        .ok_or(NsoMod0Error::InvalidMod0Offset)?;
    if mod0_text_offset < location.len() as u64 || header_end > text.memory_size {
        return Err(NsoMod0Error::InvalidMod0Offset);
    }

    let mut header = [0u8; MOD0_BASE_HEADER_SIZE];
    read_text_range(archive, mod0_text_offset, &mut header)?;
    if header.get(..4).map(|value| value == b"MOD0") != Some(true) {
        return Err(NsoMod0Error::InvalidMod0Magic);
    }

    let mod0_image_offset = text.memory_offset
        .checked_add(mod0_text_offset)
        .ok_or(NsoMod0Error::RelativeOffsetOverflow)?;

    let dynamic_image_offset = add_relative(mod0_image_offset, read_i32(&header, 4)?)?;
    if dynamic_image_offset & 7 != 0
        || !range_in_segment(archive, dynamic_image_offset, MOD0_DYNAMIC_ENTRY_MINIMUM_SIZE)
    {
        return Err(NsoMod0Error::DynamicRangeOutsideImage);
    }

    let bss_start_image_offset = add_relative(mod0_image_offset, read_i32(&header, 8)?)?;
    let bss_end_image_offset = add_relative(mod0_image_offset, read_i32(&header, 0x0c)?)?;
    let data = archive.segment(NsoSegmentKind::Data);
    let bss_base = data.memory_offset
        .checked_add(data.memory_size)
        .ok_or(NsoMod0Error::InvalidBssRange)?;
    let bss_end = bss_base
        .checked_add(archive.header().bss_size)
        .ok_or(NsoMod0Error::InvalidBssRange)?;
    let bss_absent = bss_start_image_offset == bss_end_image_offset
        && archive.header().bss_size == 0;
    if !bss_absent
        && (bss_start_image_offset < bss_base
            || bss_end_image_offset < bss_start_image_offset
            || bss_end_image_offset > bss_end)
    {
        return Err(NsoMod0Error::InvalidBssRange);
    }

    let exception_info_start_image_offset =
        add_relative(mod0_image_offset, read_i32(&header, 0x10)?)?;
    let exception_info_end_image_offset =
        add_relative(mod0_image_offset, read_i32(&header, 0x14)?)?;
    if exception_info_start_image_offset != exception_info_end_image_offset
        && (exception_info_end_image_offset < exception_info_start_image_offset
            || !range_in_segment(
                archive,
                exception_info_start_image_offset,
                exception_info_end_image_offset - exception_info_start_image_offset,
            ))
    {
        return Err(NsoMod0Error::ExceptionRangeOutsideImage);
    }

    let module_relative = read_i32(&header, 0x18)?;
    let module_object_image_offset = if module_relative == 0 {
        0
    } else {
        add_relative(mod0_image_offset, module_relative)?
    };
    if module_object_image_offset != 0
        && !((module_object_image_offset >= bss_base && module_object_image_offset < bss_end)
            || range_in_segment(archive, module_object_image_offset, 1))
    {
        return Err(NsoMod0Error::ModuleObjectOutsideImage);
    }

    Ok(NsoMod0Metadata {
        mod0_image_offset,
        dynamic_image_offset,
        bss_start_image_offset,
        bss_end_image_offset,
        exception_info_start_image_offset,
        exception_info_end_image_offset,
        module_object_image_offset,
    })
}

/// Resolve an NSO image-relative MOD0 field to a runtime guest virtual address.
pub fn resolve_mod0_guest_address(
    module_base: u64,
    image_relative_offset: u64,
) -> Result<u64, NsoMod0Error> {
    module_base
        .checked_add(image_relative_offset)
        .ok_or(NsoMod0Error::RelativeOffsetOverflow)
}

pub fn abi_self_check() -> bool {
    MOD0_BASE_HEADER_SIZE == 0x1c
        && MOD0_DYNAMIC_ENTRY_MINIMUM_SIZE == 16
        && MOD0_TEXT_LOCATION_FIELD_OFFSET == 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        nso::{NsoArchive, NSO_HEADER_SIZE},
        package::SliceSource,
        sha256,
    };

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_i32(bytes: &mut [u8], offset: usize, value: i32) {
        put32(bytes, offset, value as u32);
    }

    fn make_nso(valid: bool) -> Vec<u8> {
        let text_size = 0x1000usize;
        let rodata_size = 0x1000usize;
        let data_size = 0x1000usize;
        let bss_size = 0x1000usize;
        let text_file = NSO_HEADER_SIZE;
        let rodata_file = text_file + text_size;
        let data_file = rodata_file + rodata_size;
        let mut bytes = vec![0u8; data_file + data_size];

        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x0c, 0x38);
        put32(&mut bytes, 0x10, text_file as u32);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, text_size as u32);
        put32(&mut bytes, 0x20, rodata_file as u32);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, rodata_size as u32);
        put32(&mut bytes, 0x30, data_file as u32);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, data_size as u32);
        put32(&mut bytes, 0x3c, bss_size as u32);

        let mod0_offset = 0x80usize;
        put32(&mut bytes, text_file + 4, mod0_offset as u32);
        let header = text_file + mod0_offset;
        bytes[header..header + 4].copy_from_slice(b"MOD0");
        put_i32(&mut bytes, header + 4, 0x2500 - mod0_offset as i32);
        put_i32(&mut bytes, header + 8, 0x3000 - mod0_offset as i32);
        put_i32(&mut bytes, header + 0x0c, 0x4000 - mod0_offset as i32);
        put_i32(&mut bytes, header + 0x10, 0x1800 - mod0_offset as i32);
        put_i32(&mut bytes, header + 0x14, 0x1810 - mod0_offset as i32);
        put_i32(&mut bytes, header + 0x18, 0);

        if !valid {
            put_i32(&mut bytes, header + 4, 0x9000 - mod0_offset as i32);
        }

        for (file_start, size, hash_offset) in [
            (text_file, text_size, 0xa0usize),
            (rodata_file, rodata_size, 0xc0usize),
            (data_file, data_size, 0xe0usize),
        ] {
            let digest = sha256::digest(&bytes[file_start..file_start + size]);
            bytes[hash_offset..hash_offset + 32].copy_from_slice(&digest);
        }
        bytes
    }

    #[test]
    fn discovers_mod0_and_resolves_relative_ranges() {
        let bytes = make_nso(true);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mod0 = parse_nso_mod0(&archive).unwrap();

        assert_eq!(mod0.mod0_image_offset, 0x80);
        assert_eq!(mod0.dynamic_image_offset, 0x2500);
        assert_eq!(mod0.bss_start_image_offset, 0x3000);
        assert_eq!(mod0.bss_end_image_offset, 0x4000);
        assert_eq!(mod0.exception_info_start_image_offset, 0x1800);
        assert_eq!(mod0.exception_info_end_image_offset, 0x1810);
        assert_eq!(mod0.module_object_image_offset, 0);
        assert_eq!(
            resolve_mod0_guest_address(0x7100_0000, mod0.dynamic_image_offset),
            Ok(0x7100_2500)
        );
    }

    #[test]
    fn rejects_mod0_dynamic_pointer_outside_nso_image() {
        let bytes = make_nso(false);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            parse_nso_mod0(&archive),
            Err(NsoMod0Error::DynamicRangeOutsideImage)
        );
    }

    #[test]
    fn rejects_missing_mod0_magic_and_invalid_location() {
        let mut bytes = make_nso(true);
        let text_file = NSO_HEADER_SIZE;
        bytes[text_file + 0x80..text_file + 0x84].copy_from_slice(b"BAD0");
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::InvalidMod0Magic));

        let mut bytes = make_nso(true);
        put32(&mut bytes, text_file + 4, u32::MAX);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::InvalidMod0Offset));
    }

    #[test]
    fn rejects_invalid_bss_and_exception_ranges() {
        let mut bytes = make_nso(true);
        let text_file = NSO_HEADER_SIZE;
        let header = text_file + 0x80;
        put_i32(&mut bytes, header + 0x0c, 0x5000 - 0x80);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::InvalidBssRange));

        let mut bytes = make_nso(true);
        put_i32(&mut bytes, header + 0x14, 0x9000 - 0x80);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(
            parse_nso_mod0(&archive),
            Err(NsoMod0Error::ExceptionRangeOutsideImage)
        );
    }

    #[test]
    fn accepts_absent_bss_and_exception_metadata_when_unmapped() {
        let mut bytes = make_nso(true);
        put32(&mut bytes, 0x3c, 0);
        let text_file = NSO_HEADER_SIZE;
        let header = text_file + 0x80;
        put_i32(&mut bytes, header + 8, 0);
        put_i32(&mut bytes, header + 0x0c, 0);
        put_i32(&mut bytes, header + 0x10, 0);
        put_i32(&mut bytes, header + 0x14, 0);

        for (file_start, size, hash_offset) in [
            (text_file, 0x1000usize, 0xa0usize),
            (text_file + 0x1000, 0x1000usize, 0xc0usize),
            (text_file + 0x2000, 0x1000usize, 0xe0usize),
        ] {
            let digest = sha256::digest(&bytes[file_start..file_start + size]);
            bytes[hash_offset..hash_offset + 32].copy_from_slice(&digest);
        }
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive).unwrap().bss_start_image_offset, 0x80);
    }
}
