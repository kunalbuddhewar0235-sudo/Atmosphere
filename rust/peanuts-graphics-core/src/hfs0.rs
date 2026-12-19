//! Rust-owned bounded HFS0 metadata validation.
//! File reads and SHA-256 streaming remain outside this parser; it validates
//! every untrusted table field before any metadata is published.
use core::{mem, ptr};
use std::collections::HashSet;

pub const HEADER_SIZE: usize = 0x10;
pub const ENTRY_SIZE: usize = 0x40;
pub const MAX_ENTRY_COUNT: usize = 0x1_0000;
pub const MAX_STRING_TABLE_SIZE: usize = 8 * 1024 * 1024;

pub const OK: i32 = 0;
pub const INVALID_INPUT: i32 = 1;
pub const INVALID_HEADER: i32 = 2;
pub const INVALID_MAGIC: i32 = 3;
pub const ENTRY_COUNT_OUT_OF_RANGE: i32 = 4;
pub const STRING_TABLE_TOO_LARGE: i32 = 5;
pub const METADATA_SIZE_MISMATCH: i32 = 6;
pub const INVALID_NAME_OFFSET: i32 = 7;
pub const UNTERMINATED_NAME: i32 = 8;
pub const EMPTY_NAME: i32 = 9;
pub const INVALID_NAME: i32 = 10;
pub const DUPLICATE_NAME: i32 = 11;
pub const FILE_RANGE_OUT_OF_BOUNDS: i32 = 12;
pub const HASHED_RANGE_EXCEEDS_ENTRY: i32 = 13;
pub const OVERLAPPING_FILE_RANGES: i32 = 14;
pub const ALLOCATION_FAILURE: i32 = 15;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Hfs0EntryFfi {
    pub file_offset: u64,
    pub file_size: u64,
    pub name_offset: u32,
    pub name_length: u32,
    pub hashed_size: u32,
    pub reserved: u32,
    pub hash: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Hfs0ResultFfi {
    pub error: i32,
    pub entry_index: u32,
    pub entry_count: u32,
    pub reserved: u32,
}

#[derive(Clone, Copy)]
struct FileRange {
    start: u64,
    end: u64,
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn safe_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name != b"."
        && name != b".."
        && !name
            .iter()
            .any(|byte| *byte < 0x20 || *byte == 0x7f || *byte == b'/' || *byte == b'\\')
}

fn validate(
    header: &[u8],
    raw_entries: &[u8],
    strings: &[u8],
    data_size: u64,
) -> Result<Vec<Hfs0EntryFfi>, (i32, u32)> {
    if header.len() != HEADER_SIZE {
        return Err((INVALID_HEADER, 0));
    }
    if &header[..4] != b"HFS0" {
        return Err((INVALID_MAGIC, 0));
    }

    let count = read_u32(header, 4) as usize;
    let strings_size = read_u32(header, 8) as usize;
    if count > MAX_ENTRY_COUNT {
        return Err((ENTRY_COUNT_OUT_OF_RANGE, 0));
    }
    if strings_size > MAX_STRING_TABLE_SIZE {
        return Err((STRING_TABLE_TOO_LARGE, 0));
    }
    let expected = count
        .checked_mul(ENTRY_SIZE)
        .ok_or((METADATA_SIZE_MISMATCH, 0))?;
    if raw_entries.len() != expected || strings.len() != strings_size {
        return Err((METADATA_SIZE_MISMATCH, 0));
    }

    let mut entries = Vec::new();
    entries
        .try_reserve_exact(count)
        .map_err(|_| (ALLOCATION_FAILURE, 0))?;
    let mut ranges = Vec::new();
    ranges
        .try_reserve_exact(count)
        .map_err(|_| (ALLOCATION_FAILURE, 0))?;
    let mut names: HashSet<&[u8]> = HashSet::new();
    names
        .try_reserve(count)
        .map_err(|_| (ALLOCATION_FAILURE, 0))?;

    for index in 0..count {
        let base = index * ENTRY_SIZE;
        let offset = read_u64(raw_entries, base);
        let size = read_u64(raw_entries, base + 8);
        let name_offset = read_u32(raw_entries, base + 16) as usize;
        let hashed_size = read_u32(raw_entries, base + 20);

        if name_offset >= strings.len() {
            return Err((INVALID_NAME_OFFSET, index as u32));
        }
        let tail = &strings[name_offset..];
        let name_length = tail
            .iter()
            .position(|byte| *byte == 0)
            .ok_or((UNTERMINATED_NAME, index as u32))?;
        if name_length == 0 {
            return Err((EMPTY_NAME, index as u32));
        }
        let name = &tail[..name_length];
        if !safe_name(name) {
            return Err((INVALID_NAME, index as u32));
        }
        if !names.insert(name) {
            return Err((DUPLICATE_NAME, index as u32));
        }
        if offset > data_size || size > data_size - offset {
            return Err((FILE_RANGE_OUT_OF_BOUNDS, index as u32));
        }
        if u64::from(hashed_size) > size {
            return Err((HASHED_RANGE_EXCEEDS_ENTRY, index as u32));
        }
        if size != 0 {
            ranges.push(FileRange {
                start: offset,
                end: offset + size,
            });
        }

        let mut hash = [0u8; 32];
        hash.copy_from_slice(&raw_entries[base + 0x20..base + 0x40]);
        entries.push(Hfs0EntryFfi {
            file_offset: offset,
            file_size: size,
            name_offset: name_offset as u32,
            name_length: name_length as u32,
            hashed_size,
            reserved: 0,
            hash,
        });
    }

    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    for index in 1..ranges.len() {
        if ranges[index].start < ranges[index - 1].end {
            return Err((OVERLAPPING_FILE_RANGES, index as u32));
        }
    }
    Ok(entries)
}

/// Validate an HFS0 header, fixed-width entry table, names, hashes and data ranges.
/// # Safety
/// Every non-null input/output pointer must reference the declared readable or
/// writable region. Input and output regions must not overlap.
#[no_mangle]
pub unsafe extern "C" fn peanuts_hfs0_validate_metadata(
    header: *const u8,
    header_size: usize,
    raw_entries: *const u8,
    raw_entries_size: usize,
    string_table: *const u8,
    string_table_size: usize,
    data_region_size: u64,
    output: *mut Hfs0EntryFfi,
    output_capacity: usize,
    result: *mut Hfs0ResultFfi,
) -> i32 {
    if result.is_null() {
        return INVALID_INPUT;
    }
    unsafe {
        ptr::write(
            result,
            Hfs0ResultFfi {
                error: INVALID_INPUT,
                ..Default::default()
            },
        );
    }
    if header.is_null()
        || (raw_entries_size != 0 && raw_entries.is_null())
        || (string_table_size != 0 && string_table.is_null())
        || (output_capacity != 0 && output.is_null())
    {
        return INVALID_INPUT;
    }
    if header_size != HEADER_SIZE {
        unsafe {
            ptr::write(
                result,
                Hfs0ResultFfi {
                    error: INVALID_HEADER,
                    ..Default::default()
                },
            );
        }
        return INVALID_HEADER;
    }

    let header_slice = unsafe { core::slice::from_raw_parts(header, header_size) };
    let raw_slice = if raw_entries_size == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(raw_entries, raw_entries_size) }
    };
    let strings_slice = if string_table_size == 0 {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(string_table, string_table_size) }
    };
    let count = read_u32(header_slice, 4) as usize;
    if count > output_capacity {
        return INVALID_INPUT;
    }

    match validate(header_slice, raw_slice, strings_slice, data_region_size) {
        Ok(entries) => {
            for (index, entry) in entries.iter().enumerate() {
                unsafe {
                    ptr::write(output.add(index), *entry);
                }
            }
            unsafe {
                ptr::write(
                    result,
                    Hfs0ResultFfi {
                        error: OK,
                        entry_index: 0,
                        entry_count: entries.len() as u32,
                        reserved: 0,
                    },
                );
            }
            OK
        }
        Err((error, entry_index)) => {
            unsafe {
                ptr::write(
                    result,
                    Hfs0ResultFfi {
                        error,
                        entry_index,
                        entry_count: 0,
                        reserved: 0,
                    },
                );
            }
            error
        }
    }
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && mem::size_of::<Hfs0EntryFfi>() == 64
        && mem::size_of::<Hfs0ResultFfi>() == 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(entries: &[(u64, u64, u32, u32)], names: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut header = vec![0u8; HEADER_SIZE];
        header[..4].copy_from_slice(b"HFS0");
        header[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        header[8..12].copy_from_slice(&(names.len() as u32).to_le_bytes());
        let mut raw = vec![0u8; entries.len() * ENTRY_SIZE];
        for (index, (offset, size, name_offset, hashed_size)) in entries.iter().enumerate() {
            let base = index * ENTRY_SIZE;
            raw[base..base + 8].copy_from_slice(&offset.to_le_bytes());
            raw[base + 8..base + 16].copy_from_slice(&size.to_le_bytes());
            raw[base + 16..base + 20].copy_from_slice(&name_offset.to_le_bytes());
            raw[base + 20..base + 24].copy_from_slice(&hashed_size.to_le_bytes());
            raw[base + 0x20..base + 0x40].copy_from_slice(&[index as u8; 32]);
        }
        (header, raw)
    }

    #[test]
    fn accepts_valid_hfs0_and_hash_metadata() {
        let names = b"secure\0update\0";
        let (header, raw) = fixture(&[(0, 8, 0, 8), (8, 4, 7, 4)], names);
        let parsed = validate(&header, &raw, names, 12).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].hashed_size, 8);
        assert_eq!(parsed[0].hash, [0; 32]);
        assert_eq!(parsed[1].hash, [1; 32]);
    }

    #[test]
    fn rejects_magic_and_data_range_overflow() {
        let names = b"secure\0";
        let (mut header, raw) = fixture(&[(0, 1, 0, 1)], names);
        header[0] = b'X';
        assert_eq!(validate(&header, &raw, names, 1), Err((INVALID_MAGIC, 0)));
        let (header, raw) = fixture(&[(2, 2, 0, 1)], names);
        assert_eq!(
            validate(&header, &raw, names, 3),
            Err((FILE_RANGE_OUT_OF_BOUNDS, 0))
        );
    }

    #[test]
    fn rejects_duplicate_names_overlaps_and_hash_size_overrun() {
        let names = b"secure\0";
        let (header, raw) = fixture(&[(0, 1, 0, 1), (1, 1, 0, 1)], names);
        assert_eq!(validate(&header, &raw, names, 2), Err((DUPLICATE_NAME, 1)));
        let names = b"a\0b\0";
        let (header, raw) = fixture(&[(0, 2, 0, 2), (1, 2, 2, 2)], names);
        assert_eq!(
            validate(&header, &raw, names, 3),
            Err((OVERLAPPING_FILE_RANGES, 1))
        );
        let (header, raw) = fixture(&[(0, 2, 0, 3)], b"a\0");
        assert_eq!(
            validate(&header, &raw, b"a\0", 2),
            Err((HASHED_RANGE_EXCEEDS_ENTRY, 0))
        );
    }

    #[test]
    fn rejects_traversal_and_unterminated_names() {
        let names = b"../secure\0";
        let (header, raw) = fixture(&[(0, 1, 0, 1)], names);
        assert_eq!(validate(&header, &raw, names, 1), Err((INVALID_NAME, 0)));
        let names = b"secure";
        let (header, raw) = fixture(&[(0, 1, 0, 1)], names);
        assert_eq!(
            validate(&header, &raw, names, 1),
            Err((UNTERMINATED_NAME, 0))
        );
    }
}
