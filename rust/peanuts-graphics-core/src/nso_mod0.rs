//! Bounded Nintendo Switch NSO MOD0 discovery and relative-range validation.
//!
//! The NSO text prefix stores the MOD0 header offset at text+4. MOD0's six
//! base fields are signed 32-bit offsets relative to the MOD0 header itself.
//! This module converts those into NSO image-relative offsets and validates
//! the referenced ranges against text, rodata, data and BSS.
//!
//! It validates the LNY0/LNY1 GOT and RELRO extensions and the optional LNY2
//! version marker. The RELRO range is returned only after it is proven to be
//! page-aligned and wholly contained in the NSO data segment.

use crate::{
    nso::{NsoArchive, NsoError, NsoSegmentKind, NSO_MAX_DECOMPRESSED_SEGMENT_SIZE},
    package::{ReadAt, SourceReadError},
};

pub const MOD0_BASE_HEADER_SIZE: usize = 0x1c;
pub const MOD0_TEXT_LOCATION_FIELD_OFFSET: usize = 4;
pub const MOD0_DYNAMIC_ENTRY_MINIMUM_SIZE: u64 = 16;
pub const MOD0_LNY_EXTENSION_SIZE: usize = 0x18;
pub const MOD0_LNY2_EXTENSION_SIZE: usize = 0x0c;
pub const MOD0_RELRO_PAGE_SIZE: u64 = 0x1000;

const LNY0_MAGIC: u32 = u32::from_le_bytes(*b"LNY0");
const LNY1_MAGIC: u32 = u32::from_le_bytes(*b"LNY1");
const LNY2_MAGIC: u32 = u32::from_le_bytes(*b"LNY2");
const LNY2_SUPPORTED_VERSION: u32 = 1;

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
    InvalidLnyExtension,
    GotRangeOutsideData,
    RelroRangeOutsideData,
    RelroRangeUnaligned,
    UnsupportedLny2Version(u32),
    InvalidLny2Reserved,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NsoMod0Range {
    pub start: u64,
    pub end: u64,
}

impl NsoMod0Range {
    pub fn size(self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }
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
    /// Optional GOT range described by LNY0, relative to the NSO image base.
    pub got_range: Option<NsoMod0Range>,
    /// Optional page-aligned RELRO range described by LNY1.
    pub relro_range: Option<NsoMod0Range>,
    /// Optional LNY2 version marker; absent for older MOD0 extensions.
    pub lny2_version: Option<u32>,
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


fn parse_extension_range(
    mod0_image_offset: u64,
    start_relative: i32,
    end_relative: i32,
    data_start: u64,
    data_end: u64,
    require_page_alignment: bool,
) -> Result<Option<NsoMod0Range>, NsoMod0Error> {
    if start_relative == end_relative {
        return Ok(None);
    }
    let start = add_relative(mod0_image_offset, start_relative)?;
    let end = add_relative(mod0_image_offset, end_relative)?;
    if end <= start || start < data_start || end > data_end {
        return Err(if require_page_alignment {
            NsoMod0Error::RelroRangeOutsideData
        } else {
            NsoMod0Error::GotRangeOutsideData
        });
    }
    if require_page_alignment
        && (start % MOD0_RELRO_PAGE_SIZE != 0 || end % MOD0_RELRO_PAGE_SIZE != 0)
    {
        return Err(NsoMod0Error::RelroRangeUnaligned);
    }
    Ok(Some(NsoMod0Range { start, end }))
}

fn parse_lny_extensions(
    archive: &NsoArchive<'_>,
    mod0_text_offset: u64,
    mod0_image_offset: u64,
) -> Result<(Option<NsoMod0Range>, Option<NsoMod0Range>, Option<u32>), NsoMod0Error> {
    let text = archive.segment(NsoSegmentKind::Text);
    let extension_offset = mod0_text_offset
        .checked_add(MOD0_BASE_HEADER_SIZE as u64)
        .ok_or(NsoMod0Error::InvalidMod0Offset)?;
    let lny_end = extension_offset
        .checked_add(MOD0_LNY_EXTENSION_SIZE as u64)
        .ok_or(NsoMod0Error::InvalidMod0Offset)?;

    let (got_range, relro_range, has_lny_pair) = if lny_end > text.memory_size {
        (None, None, false)
    } else {
        let mut extension = [0u8; MOD0_LNY_EXTENSION_SIZE];
        read_text_range(archive, extension_offset, &mut extension)?;
        let lny0 = read_u32(&extension, 0)? == LNY0_MAGIC;
        let lny1 = read_u32(&extension, 0x0c)? == LNY1_MAGIC;
        match (lny0, lny1) {
            (false, false) => (None, None, false),
            (true, true) => {
                let data = archive.segment(NsoSegmentKind::Data);
                let data_start = data.memory_offset;
                let data_end = data_start.checked_add(data.memory_size)
                    .ok_or(NsoMod0Error::InvalidMod0Offset)?;

                let got = parse_extension_range(
                    mod0_image_offset,
                    read_i32(&extension, 4)?,
                    read_i32(&extension, 8)?,
                    data_start,
                    data_end,
                    false,
                )?;
                let relro = parse_extension_range(
                    mod0_image_offset,
                    read_i32(&extension, 0x10)?,
                    read_i32(&extension, 0x14)?,
                    data_start,
                    data_end,
                    true,
                )?;
                (got, relro, true)
            }
            _ => return Err(NsoMod0Error::InvalidLnyExtension),
        }
    };

    let lny2_offset = extension_offset
        .checked_add(MOD0_LNY_EXTENSION_SIZE as u64)
        .ok_or(NsoMod0Error::InvalidMod0Offset)?;
    let lny2_end = lny2_offset
        .checked_add(MOD0_LNY2_EXTENSION_SIZE as u64)
        .ok_or(NsoMod0Error::InvalidMod0Offset)?;
    let lny2_version = if lny2_end <= text.memory_size {
        let mut lny2 = [0u8; MOD0_LNY2_EXTENSION_SIZE];
        read_text_range(archive, lny2_offset, &mut lny2)?;
        if read_u32(&lny2, 0)? == LNY2_MAGIC {
            if !has_lny_pair {
                return Err(NsoMod0Error::InvalidLnyExtension);
            }
            let version = read_u32(&lny2, 4)?;
            if version != LNY2_SUPPORTED_VERSION {
                return Err(NsoMod0Error::UnsupportedLny2Version(version));
            }
            if read_u32(&lny2, 8)? != 0 {
                return Err(NsoMod0Error::InvalidLny2Reserved);
            }
            Some(version)
        } else {
            None
        }
    } else {
        None
    };

    Ok((got_range, relro_range, lny2_version))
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

    let (got_range, relro_range, lny2_version) =
        parse_lny_extensions(archive, mod0_text_offset, mod0_image_offset)?;

    Ok(NsoMod0Metadata {
        mod0_image_offset,
        dynamic_image_offset,
        bss_start_image_offset,
        bss_end_image_offset,
        exception_info_start_image_offset,
        exception_info_end_image_offset,
        module_object_image_offset,
        got_range,
        relro_range,
        lny2_version,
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
        && MOD0_LNY_EXTENSION_SIZE == 0x18
        && MOD0_LNY2_EXTENSION_SIZE == 0x0c
        && MOD0_RELRO_PAGE_SIZE == 0x1000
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
    fn parses_lny0_got_lny1_relro_and_lny2_version() {
        let mut bytes = make_nso(true);
        let text_file = NSO_HEADER_SIZE;
        let mod0_text = 0x80usize;
        let extension = text_file + mod0_text + MOD0_BASE_HEADER_SIZE;
        bytes[extension..extension + 4].copy_from_slice(b"LNY0");
        put_i32(&mut bytes, extension + 4, 0x2020 - mod0_text as i32);
        put_i32(&mut bytes, extension + 8, 0x2040 - mod0_text as i32);
        bytes[extension + 0x0c..extension + 0x10].copy_from_slice(b"LNY1");
        put_i32(&mut bytes, extension + 0x10, 0x2000 - mod0_text as i32);
        put_i32(&mut bytes, extension + 0x14, 0x3000 - mod0_text as i32);
        bytes[extension + 0x18..extension + 0x1c].copy_from_slice(b"LNY2");
        put32(&mut bytes, extension + 0x1c, 1);
        put32(&mut bytes, extension + 0x20, 0);

        for (file_start, size, hash_offset) in [
            (NSO_HEADER_SIZE, 0x1000usize, 0xa0usize),
            (NSO_HEADER_SIZE + 0x1000, 0x1000usize, 0xc0usize),
            (NSO_HEADER_SIZE + 0x2000, 0x1000usize, 0xe0usize),
        ] {
            let digest = sha256::digest(&bytes[file_start..file_start + size]);
            bytes[hash_offset..hash_offset + 32].copy_from_slice(&digest);
        }

        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        let mod0 = parse_nso_mod0(&archive).unwrap();
        assert_eq!(mod0.got_range, Some(NsoMod0Range { start: 0x2020, end: 0x2040 }));
        assert_eq!(mod0.relro_range, Some(NsoMod0Range { start: 0x2000, end: 0x3000 }));
        assert_eq!(mod0.lny2_version, Some(1));
    }

    #[test]
    fn rejects_partial_lny_pairs_bad_lny2_and_unaligned_relro() {
        let mut bytes = make_nso(true);
        let text_file = NSO_HEADER_SIZE;
        let extension = text_file + 0x80 + MOD0_BASE_HEADER_SIZE;
        bytes[extension..extension + 4].copy_from_slice(b"LNY0");
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::InvalidLnyExtension));

        let mut bytes = make_nso(true);
        bytes[extension..extension + 4].copy_from_slice(b"LNY0");
        put_i32(&mut bytes, extension + 4, 0x2020 - 0x80);
        put_i32(&mut bytes, extension + 8, 0x2040 - 0x80);
        bytes[extension + 0x0c..extension + 0x10].copy_from_slice(b"LNY1");
        put_i32(&mut bytes, extension + 0x10, 0x2001 - 0x80);
        put_i32(&mut bytes, extension + 0x14, 0x3000 - 0x80);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::RelroRangeUnaligned));

        let mut bytes = make_nso(true);
        bytes[extension..extension + 4].copy_from_slice(b"LNY0");
        put_i32(&mut bytes, extension + 4, 0x2020 - 0x80);
        put_i32(&mut bytes, extension + 8, 0x2040 - 0x80);
        bytes[extension + 0x0c..extension + 0x10].copy_from_slice(b"LNY1");
        put_i32(&mut bytes, extension + 0x10, 0x2000 - 0x80);
        put_i32(&mut bytes, extension + 0x14, 0x3000 - 0x80);
        bytes[extension + 0x18..extension + 0x1c].copy_from_slice(b"LNY2");
        put32(&mut bytes, extension + 0x1c, 2);
        put32(&mut bytes, extension + 0x20, 0);
        let source = SliceSource::new(&bytes);
        let archive = NsoArchive::parse(&source).unwrap();
        assert_eq!(parse_nso_mod0(&archive), Err(NsoMod0Error::UnsupportedLny2Version(2)));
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
