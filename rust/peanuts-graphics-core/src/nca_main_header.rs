//! Rust-owned structural parser for decrypted NCA main headers.
//!
//! Decryption and NCA header Sign1 verification remain separate operations.
//! This module performs bounded, allocation-free structural validation and
//! publishes metadata only after every field and section range is valid.

use core::{cmp, mem, ptr};

const MAIN_HEADER_SIZE: usize = 0x400;
const ENCRYPTED_HEADER_REGION_SIZE: u64 = 0xC00;
const SECTOR_SIZE: u64 = 0x200;
const HEADER_SECTOR_COUNT: u32 = 6;
const MAGIC_OFFSET: usize = 0x200;
const RIGHTS_ID_OFFSET: usize = 0x230;
const FILE_SYSTEM_INFO_OFFSET: usize = 0x240;
const MAX_HEADER_SIGNATURE_KEY_GENERATION: u8 = 1;

pub const ERROR_NONE: i32 = 0;
pub const ERROR_INVALID_BUFFER: i32 = 1;
pub const ERROR_BUFFER_TOO_SMALL: i32 = 2;
pub const ERROR_ENTRY_TOO_SMALL: i32 = 3;
pub const ERROR_INVALID_MAGIC: i32 = 4;
pub const ERROR_INVALID_DISTRIBUTION_TYPE: i32 = 5;
pub const ERROR_INVALID_CONTENT_TYPE: i32 = 6;
pub const ERROR_INVALID_CONTENT_SIZE: i32 = 7;
pub const ERROR_CONTENT_SIZE_EXCEEDS_ENTRY: i32 = 8;
pub const ERROR_UNSUPPORTED_HEADER_SIGNATURE_GENERATION: i32 = 9;
pub const ERROR_INVALID_SECTION_RANGE: i32 = 10;
pub const ERROR_SECTION_OVERLAPS_HEADER: i32 = 11;
pub const ERROR_SECTION_OUT_OF_BOUNDS: i32 = 12;
pub const ERROR_OVERLAPPING_SECTIONS: i32 = 13;

/// Exact 16-byte NCA FsInfo record shared with Atmosphère and the C++ bridge.
/// FsHeader region records, not this raw hash_sectors word, define hash/data extents.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NcaFileSystemInfoFfi {
    pub start_sector: u32,
    pub end_sector: u32,
    pub hash_sectors: u32,
    pub reserved: u32,
}

const _: () = {
    assert!(mem::size_of::<NcaFileSystemInfoFfi>() == 16);
    assert!(mem::offset_of!(NcaFileSystemInfoFfi, start_sector) == 0);
    assert!(mem::offset_of!(NcaFileSystemInfoFfi, end_sector) == 4);
    assert!(mem::offset_of!(NcaFileSystemInfoFfi, hash_sectors) == 8);
    assert!(mem::offset_of!(NcaFileSystemInfoFfi, reserved) == 12);
};

/// Fixed-width C ABI structure shared with the Android C++ adapter.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct NcaMainHeaderMetadataFfi {
    pub format_version: u8,
    pub distribution_type: u8,
    pub content_type: u8,
    pub key_generation: u8,
    pub key_generation2: u8,
    pub proper_key_generation: u8,
    pub key_index: u8,
    pub header_signature_key_generation: u8,
    pub content_size: u64,
    pub program_id: u64,
    pub content_index: u32,
    pub sdk_addon_version: u32,
    pub has_rights_id: u8,
    pub reserved: [u8; 3],
    pub section_count: u32,
    pub rights_id: [u8; 16],
    pub file_systems: [NcaFileSystemInfoFfi; 4],
}

const _: () = {
    assert!(mem::size_of::<NcaMainHeaderMetadataFfi>() == 120);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, content_size) == 8);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, program_id) == 16);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, content_index) == 24);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, sdk_addon_version) == 28);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, has_rights_id) == 32);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, section_count) == 36);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, rights_id) == 40);
    assert!(mem::offset_of!(NcaMainHeaderMetadataFfi, file_systems) == 56);
};

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
        bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7],
    ])
}

fn parse_format_version(magic: &[u8]) -> Result<u8, i32> {
    if magic.len() != 4 || &magic[0..3] != b"NCA" {
        return Err(ERROR_INVALID_MAGIC);
    }
    match magic[3] {
        b'0' => Ok(0),
        b'1' => Ok(1),
        b'2' => Ok(2),
        b'3' => Ok(3),
        _ => Err(ERROR_INVALID_MAGIC),
    }
}

pub(crate) fn parse_decrypted_header(
    header: &[u8],
    nca_entry_size: u64,
) -> Result<NcaMainHeaderMetadataFfi, i32> {
    if header.len() < MAIN_HEADER_SIZE {
        return Err(ERROR_BUFFER_TOO_SMALL);
    }
    if nca_entry_size < ENCRYPTED_HEADER_REGION_SIZE {
        return Err(ERROR_ENTRY_TOO_SMALL);
    }

    let version = parse_format_version(&header[MAGIC_OFFSET..MAGIC_OFFSET + 4])?;
    let distribution = header[0x204];
    if distribution > 1 {
        return Err(ERROR_INVALID_DISTRIBUTION_TYPE);
    }

    let content_type = header[0x205];
    if content_type > 5 {
        return Err(ERROR_INVALID_CONTENT_TYPE);
    }

    let content_size = read_u64(header, 0x208);
    if content_size < ENCRYPTED_HEADER_REGION_SIZE {
        return Err(ERROR_INVALID_CONTENT_SIZE);
    }
    if content_size > nca_entry_size {
        return Err(ERROR_CONTENT_SIZE_EXCEEDS_ENTRY);
    }

    let signature_generation = header[0x221];
    if signature_generation > MAX_HEADER_SIGNATURE_KEY_GENERATION {
        return Err(ERROR_UNSUPPORTED_HEADER_SIGNATURE_GENERATION);
    }

    let key_generation = header[0x206];
    let key_generation2 = header[0x220];
    let mut candidate = NcaMainHeaderMetadataFfi {
        format_version: version,
        distribution_type: distribution,
        content_type,
        key_generation,
        key_generation2,
        proper_key_generation: cmp::max(key_generation, key_generation2),
        key_index: header[0x207],
        header_signature_key_generation: signature_generation,
        content_size,
        program_id: read_u64(header, 0x210),
        content_index: read_u32(header, 0x218),
        sdk_addon_version: read_u32(header, 0x21C),
        ..NcaMainHeaderMetadataFfi::default()
    };

    candidate.rights_id.copy_from_slice(
        &header[RIGHTS_ID_OFFSET..RIGHTS_ID_OFFSET + 16],
    );
    candidate.has_rights_id = u8::from(candidate.rights_id.iter().any(|value| *value != 0));

    for index in 0..candidate.file_systems.len() {
        let offset = FILE_SYSTEM_INFO_OFFSET + index * 0x10;
        let info = NcaFileSystemInfoFfi {
            start_sector: read_u32(header, offset),
            end_sector: read_u32(header, offset + 4),
            hash_sectors: read_u32(header, offset + 8),
            reserved: read_u32(header, offset + 12),
        };

        if info.start_sector == 0 && info.end_sector == 0 {
            candidate.file_systems[index] = info;
            continue;
        }
        if info.start_sector == 0
            || info.end_sector == 0
            || info.start_sector >= info.end_sector
        {
            return Err(ERROR_INVALID_SECTION_RANGE);
        }
        if info.start_sector < HEADER_SECTOR_COUNT {
            return Err(ERROR_SECTION_OVERLAPS_HEADER);
        }

        let end_bytes = u64::from(info.end_sector)
            .checked_mul(SECTOR_SIZE)
            .ok_or(ERROR_SECTION_OUT_OF_BOUNDS)?;
        if end_bytes > candidate.content_size || end_bytes > nca_entry_size {
            return Err(ERROR_SECTION_OUT_OF_BOUNDS);
        }

        candidate.file_systems[index] = info;
        candidate.section_count += 1;
    }

    for lhs_index in 0..candidate.file_systems.len() {
        let lhs = candidate.file_systems[lhs_index];
        if lhs.start_sector == 0 && lhs.end_sector == 0 {
            continue;
        }
        for rhs_index in (lhs_index + 1)..candidate.file_systems.len() {
            let rhs = candidate.file_systems[rhs_index];
            if rhs.start_sector == 0 && rhs.end_sector == 0 {
                continue;
            }
            if lhs.start_sector < rhs.end_sector && rhs.start_sector < lhs.end_sector {
                return Err(ERROR_OVERLAPPING_SECTIONS);
            }
        }
    }

    Ok(candidate)
}

/// Parse a decrypted 0x400-byte NCA main header.
///
/// # Safety
/// header must reference at least header_size readable bytes, and output must
/// reference a writable metadata structure. Output is written only on success.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_main_header_parse_decrypted(
    header: *const u8,
    header_size: usize,
    nca_entry_size: u64,
    output: *mut NcaMainHeaderMetadataFfi,
) -> i32 {
    if header.is_null() || output.is_null() {
        return ERROR_INVALID_BUFFER;
    }
    if header_size < MAIN_HEADER_SIZE {
        return ERROR_BUFFER_TOO_SMALL;
    }

    let header_bytes = unsafe { core::slice::from_raw_parts(header, MAIN_HEADER_SIZE) };
    match parse_decrypted_header(header_bytes, nca_entry_size) {
        Ok(metadata) => {
            unsafe { ptr::write(output, metadata) };
            ERROR_NONE
        }
        Err(error) => error,
    }
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && mem::size_of::<NcaFileSystemInfoFfi>() == 16
        && mem::size_of::<NcaMainHeaderMetadataFfi>() == 120
        && MAIN_HEADER_SIZE == 0x400
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_header() -> [u8; MAIN_HEADER_SIZE] {
        let mut bytes = [0u8; MAIN_HEADER_SIZE];
        bytes[0x200..0x204].copy_from_slice(b"NCA3");
        bytes[0x204] = 1;
        bytes[0x205] = 2;
        bytes[0x206] = 4;
        bytes[0x207] = 1;
        bytes[0x208..0x210].copy_from_slice(&0x4000u64.to_le_bytes());
        bytes[0x210..0x218].copy_from_slice(&0x0102030405060708u64.to_le_bytes());
        bytes[0x218..0x21c].copy_from_slice(&0x11223344u32.to_le_bytes());
        bytes[0x21c..0x220].copy_from_slice(&0x55667788u32.to_le_bytes());
        bytes[0x220] = 7;
        bytes[0x221] = 1;
        for index in 0..16 {
            bytes[0x230 + index] = (index + 1) as u8;
        }
        bytes[0x240..0x244].copy_from_slice(&6u32.to_le_bytes());
        bytes[0x244..0x248].copy_from_slice(&16u32.to_le_bytes());
        bytes[0x248..0x24c].copy_from_slice(&1u32.to_le_bytes());
        bytes[0x24c..0x250].copy_from_slice(&0xA1B2_C3D4u32.to_le_bytes());
        bytes
    }

    #[test]
    fn parses_fields_and_all_supported_magic_versions() {
        let mut bytes = valid_header();
        let parsed = parse_decrypted_header(&bytes, 0x4000).unwrap();
        assert_eq!(parsed.format_version, 3);
        assert_eq!(parsed.distribution_type, 1);
        assert_eq!(parsed.content_type, 2);
        assert_eq!(parsed.key_generation, 4);
        assert_eq!(parsed.key_generation2, 7);
        assert_eq!(parsed.proper_key_generation, 7);
        assert_eq!(parsed.key_index, 1);
        assert_eq!(parsed.header_signature_key_generation, 1);
        assert_eq!(parsed.content_size, 0x4000);
        assert_eq!(parsed.program_id, 0x0102030405060708);
        assert_eq!(parsed.content_index, 0x11223344);
        assert_eq!(parsed.sdk_addon_version, 0x55667788);
        assert_eq!(parsed.has_rights_id, 1);
        assert_eq!(parsed.rights_id[0], 1);
        assert_eq!(parsed.rights_id[15], 16);
        assert_eq!(parsed.section_count, 1);
        assert_eq!(parsed.file_systems[0].start_sector, 6);
        assert_eq!(parsed.file_systems[0].end_sector, 16);
        assert_eq!(parsed.file_systems[0].hash_sectors, 1);
        assert_eq!(parsed.file_systems[0].reserved, 0xA1B2_C3D4);

        for version in 0..=3 {
            bytes[0x203] = b'0' + version;
            assert_eq!(parse_decrypted_header(&bytes, 0x4000).unwrap().format_version, version);
        }
    }

    #[test]
    fn rejects_invalid_input_and_header_fields() {
        let bytes = valid_header();
        assert_eq!(parse_decrypted_header(&bytes[..0x3ff], 0x4000), Err(ERROR_BUFFER_TOO_SMALL));
        assert_eq!(parse_decrypted_header(&bytes, 0xBFF), Err(ERROR_ENTRY_TOO_SMALL));

        let mut malformed = bytes;
        malformed[0x200] = b'X';
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_MAGIC));

        malformed = bytes;
        malformed[0x204] = 2;
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_DISTRIBUTION_TYPE));

        malformed = bytes;
        malformed[0x205] = 6;
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_CONTENT_TYPE));

        malformed = bytes;
        malformed[0x208..0x210].copy_from_slice(&0xBFFu64.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_CONTENT_SIZE));

        malformed = bytes;
        malformed[0x208..0x210].copy_from_slice(&0x4001u64.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_CONTENT_SIZE_EXCEEDS_ENTRY));

        malformed = bytes;
        malformed[0x221] = 2;
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_UNSUPPORTED_HEADER_SIGNATURE_GENERATION));
    }

    #[test]
    fn rejects_malformed_section_ranges() {
        let bytes = valid_header();
        let mut malformed = bytes;
        malformed[0x240..0x244].copy_from_slice(&0u32.to_le_bytes());
        malformed[0x244..0x248].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_SECTION_RANGE));

        malformed = bytes;
        malformed[0x240..0x244].copy_from_slice(&16u32.to_le_bytes());
        malformed[0x244..0x248].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_INVALID_SECTION_RANGE));

        malformed = bytes;
        malformed[0x240..0x244].copy_from_slice(&5u32.to_le_bytes());
        malformed[0x244..0x248].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_SECTION_OVERLAPS_HEADER));

        malformed = bytes;
        malformed[0x244..0x248].copy_from_slice(&33u32.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_SECTION_OUT_OF_BOUNDS));

        malformed = bytes;
        malformed[0x250..0x254].copy_from_slice(&15u32.to_le_bytes());
        malformed[0x254..0x258].copy_from_slice(&20u32.to_le_bytes());
        assert_eq!(parse_decrypted_header(&malformed, 0x4000), Err(ERROR_OVERLAPPING_SECTIONS));
    }

    #[test]
    fn accepts_disjoint_sections_and_empty_rights_id() {
        let mut bytes = valid_header();
        bytes[0x250..0x254].copy_from_slice(&16u32.to_le_bytes());
        bytes[0x254..0x258].copy_from_slice(&20u32.to_le_bytes());
        bytes[0x230..0x240].fill(0);
        let parsed = parse_decrypted_header(&bytes, 0x4000).unwrap();
        assert_eq!(parsed.section_count, 2);
        assert_eq!(parsed.has_rights_id, 0);
    }

    #[test]
    fn validates_fixed_abi_layout() {
        assert!(abi_self_check());
        assert_eq!(mem::size_of::<NcaMainHeaderMetadataFfi>(), 120);
    }
}
