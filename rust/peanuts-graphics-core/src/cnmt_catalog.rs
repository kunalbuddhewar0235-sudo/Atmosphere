//! CNMT-to-package catalog reconciliation in Rust.
//!
//! The verifier compares only bounded metadata (content IDs and declared
//! sizes). It never reads NCA payloads or performs content hashing.

use core::{mem, ptr, slice};
use std::collections::HashMap;

pub const CATALOG_OK: i32 = 0;
pub const CATALOG_INVALID_INPUT: i32 = 1;
pub const CATALOG_INVALID_RECORD_SIZE: i32 = 2;
pub const CATALOG_DUPLICATE_CONTENT_RECORD: i32 = 3;
pub const CATALOG_CONTENT_NOT_FOUND: i32 = 4;
pub const CATALOG_DUPLICATE_PACKAGE_ENTRY: i32 = 5;
pub const CATALOG_CONTENT_SIZE_MISMATCH: i32 = 6;
pub const CATALOG_ALLOCATION_FAILURE: i32 = 7;

pub const CATALOG_MAXIMUM_PACKAGE_ENTRIES: usize = 65_536;
pub const CATALOG_MAXIMUM_CONTENT_RECORDS: usize = 4_096;
pub const CATALOG_NCA_NAME_BYTES: usize = 36;
pub const CATALOG_MAXIMUM_CONTENT_SIZE: u64 = 0xFF_FFFF_FFFF;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PackageEntryFfi {
    pub name: *const u8,
    pub name_bytes: usize,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CatalogResultFfi {
    pub error: i32,
    pub reserved: u32,
    pub failing_record_index: usize,
    pub content_record_count: usize,
    pub matched_content_record_count: usize,
}

#[derive(Clone, Copy)]
struct ContentState {
    first_record_index: usize,
    duplicate_content_record: bool,
    package_entry_size: Option<u64>,
    duplicate_package_entry: bool,
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

fn decode_canonical_nca_name(name: &[u8]) -> Option<[u8; 16]> {
    if name.len() != CATALOG_NCA_NAME_BYTES || &name[32..] != b".nca" {
        return None;
    }
    let mut content_id = [0u8; 16];
    for index in 0..16 {
        let high = hex_nibble(name[index * 2])?;
        let low = hex_nibble(name[index * 2 + 1])?;
        content_id[index] = (high << 4) | low;
    }
    Some(content_id)
}

pub fn make_nca_entry_name(content_id: &[u8; 16], output: &mut [u8; 36]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (index, value) in content_id.iter().copied().enumerate() {
        output[index * 2] = HEX[(value >> 4) as usize];
        output[index * 2 + 1] = HEX[(value & 0x0f) as usize];
    }
    output[32..].copy_from_slice(b".nca");
}

fn verify_catalog(
    package_entries: &[PackageEntryFfi],
    content_records: &[crate::cnmt::CnmtContentRecordFfi],
) -> CatalogResultFfi {
    let mut result = CatalogResultFfi {
        content_record_count: content_records.len(),
        failing_record_index: usize::MAX,
        ..CatalogResultFfi::default()
    };

    if package_entries.len() > CATALOG_MAXIMUM_PACKAGE_ENTRIES
        || content_records.len() > CATALOG_MAXIMUM_CONTENT_RECORDS
    {
        result.error = CATALOG_INVALID_INPUT;
        return result;
    }

    // Build only the lookup entries requested by CNMT, not a duplicate index
    // of every package NCA. This caps the main table at 4,096 compact keys even
    // when an NSP/XCI contains the maximum 65,536 archive entries.
    let mut content_by_id: HashMap<[u8; 16], ContentState> = HashMap::new();
    if content_by_id.try_reserve(content_records.len()).is_err() {
        result.error = CATALOG_ALLOCATION_FAILURE;
        return result;
    }

    for (index, record) in content_records.iter().enumerate() {
        match content_by_id.entry(record.content_id) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(ContentState {
                    first_record_index: index,
                    duplicate_content_record: false,
                    package_entry_size: None,
                    duplicate_package_entry: false,
                });
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                slot.get_mut().duplicate_content_record = true;
            }
        }
    }

    // Walk package names once. Unreferenced NCAs never enter a Rust container.
    // The lookup owns only IDs already present in the bounded CNMT table.
    for entry in package_entries {
        if entry.size == 0 || entry.name_bytes != CATALOG_NCA_NAME_BYTES {
            continue;
        }
        if entry.name.is_null() {
            result.error = CATALOG_INVALID_INPUT;
            return result;
        }
        // SAFETY: the caller guarantees each descriptor's name pointer
        // references 36 readable bytes for this synchronous call.
        let name = unsafe { slice::from_raw_parts(entry.name, CATALOG_NCA_NAME_BYTES) };
        let Some(content_id) = decode_canonical_nca_name(name) else {
            continue;
        };
        let Some(content_state) = content_by_id.get_mut(&content_id) else {
            continue;
        };

        if content_state.package_entry_size.is_some() {
            content_state.duplicate_package_entry = true;
        } else {
            content_state.package_entry_size = Some(entry.size);
        }
    }

    // Preserve the original error precedence: validate each CNMT record in
    // record order, checking its size before duplicate IDs, package duplicates,
    // and size mismatches. Earlier successful matches remain visible on failure.
    for (index, record) in content_records.iter().enumerate() {
        if record.size == 0 || record.size > CATALOG_MAXIMUM_CONTENT_SIZE {
            result.error = CATALOG_INVALID_RECORD_SIZE;
            result.failing_record_index = index;
            return result;
        }

        let content_state = content_by_id
            .get(&record.content_id)
            .expect("every CNMT record seeded the bounded lookup");
        if content_state.first_record_index != index {
            result.error = CATALOG_DUPLICATE_CONTENT_RECORD;
            result.failing_record_index = index;
            return result;
        }
        let Some(package_size) = content_state.package_entry_size else {
            result.error = CATALOG_CONTENT_NOT_FOUND;
            result.failing_record_index = index;
            return result;
        };
        if content_state.duplicate_package_entry {
            result.error = CATALOG_DUPLICATE_PACKAGE_ENTRY;
            result.failing_record_index = index;
            return result;
        }
        if package_size != record.size {
            result.error = CATALOG_CONTENT_SIZE_MISMATCH;
            result.failing_record_index = index;
            return result;
        }

        result.matched_content_record_count += 1;
    }

    result
}

/// Formats one 16-byte content ID as the canonical 32-hex-digit .nca name.
///
/// # Safety
/// Both pointers must be non-null and reference 16 readable input bytes and
/// 36 writable output bytes respectively. The regions must not overlap.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_make_nca_entry_name(
    content_id: *const u8,
    output: *mut u8,
) -> i32 {
    if content_id.is_null() || output.is_null() {
        return CATALOG_INVALID_INPUT;
    }
    let input = unsafe { slice::from_raw_parts(content_id, 16) };
    let mut id = [0u8; 16];
    id.copy_from_slice(input);
    let mut name = [0u8; CATALOG_NCA_NAME_BYTES];
    make_nca_entry_name(&id, &mut name);
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr(), output, name.len());
    }
    CATALOG_OK
}

/// Reconciles the package NCA catalog against parsed CNMT content records.
///
/// # Safety
/// Non-null arrays must reference their declared number of initialized
/// descriptors/records. Each entry name must reference 36 readable bytes when
/// its declared length is 36. Output must be writable and must not alias any
/// input region. The function retains no pointer after returning.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_verify_package_catalog(
    package_entries: *const PackageEntryFfi,
    package_entry_count: usize,
    content_records: *const crate::cnmt::CnmtContentRecordFfi,
    content_record_count: usize,
    output: *mut CatalogResultFfi,
) -> i32 {
    if output.is_null()
        || (package_entry_count != 0 && package_entries.is_null())
        || (content_record_count != 0 && content_records.is_null())
    {
        return CATALOG_INVALID_INPUT;
    }
    unsafe {
        ptr::write(
            output,
            CatalogResultFfi {
                error: CATALOG_INVALID_INPUT,
                reserved: 0,
                failing_record_index: usize::MAX,
                content_record_count: 0,
                matched_content_record_count: 0,
            },
        );
    }

    if package_entry_count > CATALOG_MAXIMUM_PACKAGE_ENTRIES
        || content_record_count > CATALOG_MAXIMUM_CONTENT_RECORDS
    {
        let invalid = CatalogResultFfi {
            error: CATALOG_INVALID_INPUT,
            reserved: 0,
            failing_record_index: usize::MAX,
            content_record_count,
            matched_content_record_count: 0,
        };
        unsafe { ptr::write(output, invalid) };
        return CATALOG_INVALID_INPUT;
    }

    let entries: &[PackageEntryFfi] = if package_entry_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(package_entries, package_entry_count) }
    };
    let records: &[crate::cnmt::CnmtContentRecordFfi] = if content_record_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(content_records, content_record_count) }
    };

    let result = verify_catalog(entries, records);
    unsafe { ptr::write(output, result) };
    result.error
}

pub fn abi_self_check() -> bool {
    mem::size_of::<PackageEntryFfi>() == 24
        && mem::size_of::<CatalogResultFfi>() == 32
}

const _: () = {
    assert!(mem::size_of::<PackageEntryFfi>() == 24);
    assert!(mem::size_of::<CatalogResultFfi>() == 32);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cnmt::CnmtContentRecordFfi;

    fn content_id(seed: u8) -> [u8; 16] {
        let mut id = [0; 16];
        for (index, byte) in id.iter_mut().enumerate() {
            *byte = seed.wrapping_add(index as u8);
        }
        id
    }

    fn record(seed: u8, size: u64) -> CnmtContentRecordFfi {
        CnmtContentRecordFfi {
            content_id: content_id(seed),
            size,
            ..CnmtContentRecordFfi::default()
        }
    }

    fn entry(id: [u8; 16], size: u64) -> (Vec<u8>, PackageEntryFfi) {
        let mut name = vec![0; CATALOG_NCA_NAME_BYTES];
        make_nca_entry_name(&id, (&mut name[..]).try_into().unwrap());
        let descriptor = PackageEntryFfi {
            name: name.as_ptr(),
            name_bytes: name.len(),
            size,
        };
        (name, descriptor)
    }

    #[test]
    fn makes_canonical_nca_name() {
        let id = core::array::from_fn(|index| index as u8);
        let mut name = [0; 36];
        make_nca_entry_name(&id, &mut name);
        assert_eq!(&name, b"000102030405060708090a0b0c0d0e0f.nca");
    }

    #[test]
    fn matches_catalog_entries_by_id_and_size() {
        let first = record(0x10, 0x1200);
        let second = record(0x40, 0x3400);
        let (first_name, first_entry) = entry(first.content_id, first.size);
        let (second_name, second_entry) = entry(second.content_id, second.size);
        let meta_name = b"0123456789abcdef0123456789abcdef.cnmt.nca";
        let meta_entry = PackageEntryFfi {
            name: meta_name.as_ptr(),
            name_bytes: meta_name.len(),
            size: 0x10000,
        };
        let entries = [first_entry, second_entry, meta_entry];
        let result = verify_catalog(&entries, &[first, second]);
        assert_eq!(result.error, CATALOG_OK);
        assert_eq!(result.content_record_count, 2);
        assert_eq!(result.matched_content_record_count, 2);
        drop((first_name, second_name));
    }

    #[test]
    fn rejects_missing_and_size_mismatch() {
        let missing = record(0x21, 0x2000);
        let result = verify_catalog(&[], &[missing]);
        assert_eq!(result.error, CATALOG_CONTENT_NOT_FOUND);
        assert_eq!(result.failing_record_index, 0);

        let expected = record(0x22, 0x2000);
        let (name, entry_value) = entry(expected.content_id, expected.size + 1);
        let result = verify_catalog(&[entry_value], &[expected]);
        assert_eq!(result.error, CATALOG_CONTENT_SIZE_MISMATCH);
        assert_eq!(result.failing_record_index, 0);
        drop(name);
    }

    #[test]
    fn rejects_duplicate_package_names_and_content_ids() {
        let expected = record(0x23, 0x3000);
        let (name_a, entry_a) = entry(expected.content_id, expected.size);
        let (name_b, entry_b) = entry(expected.content_id, expected.size);
        let result = verify_catalog(&[entry_a, entry_b], &[expected]);
        assert_eq!(result.error, CATALOG_DUPLICATE_PACKAGE_ENTRY);
        assert_eq!(result.failing_record_index, 0);

        let result = verify_catalog(&[entry_a], &[expected, expected]);
        assert_eq!(result.error, CATALOG_DUPLICATE_CONTENT_RECORD);
        assert_eq!(result.failing_record_index, 1);
        assert_eq!(result.matched_content_record_count, 1);
        drop((name_a, name_b));
    }

    #[test]
    fn ignores_zero_sized_entries_and_noncanonical_names() {
        let expected = record(0x24, 0x4000);
        let (name, good) = entry(expected.content_id, expected.size);
        let zero = PackageEntryFfi {
            size: 0,
            ..good
        };
        let mut uppercase = name.clone();
        uppercase[..32].make_ascii_uppercase();
        let uppercase_entry = PackageEntryFfi {
            name: uppercase.as_ptr(),
            name_bytes: uppercase.len(),
            size: expected.size,
        };
        let result = verify_catalog(&[zero, uppercase_entry], &[expected]);
        assert_eq!(result.error, CATALOG_CONTENT_NOT_FOUND);
        drop((name, uppercase));
    }

    #[test]
    fn enforces_cnmt_u40_size_and_record_count_limits() {
        let too_large = record(0x25, CATALOG_MAXIMUM_CONTENT_SIZE + 1);
        let result = verify_catalog(&[], &[too_large]);
        assert_eq!(result.error, CATALOG_INVALID_RECORD_SIZE);
        assert_eq!(result.failing_record_index, 0);

        let invalid_count = vec![record(0x26, 0x1000); CATALOG_MAXIMUM_CONTENT_RECORDS + 1];
        let result = verify_catalog(&[], &invalid_count);
        assert_eq!(result.error, CATALOG_INVALID_INPUT);
    }


    #[test]
    fn c_abi_formats_name_and_verifies_borrowed_catalog_inputs() {
        let id = content_id(0x31);
        let mut formatted = [0u8; CATALOG_NCA_NAME_BYTES];
        let format_status = unsafe {
            peanuts_cnmt_make_nca_entry_name(id.as_ptr(), formatted.as_mut_ptr())
        };
        assert_eq!(format_status, CATALOG_OK);

        let expected = record(0x31, 0x8000);
        let (name, descriptor) = entry(expected.content_id, expected.size);
        let mut summary = CatalogResultFfi::default();
        let status = unsafe {
            peanuts_cnmt_verify_package_catalog(
                &descriptor,
                1,
                &expected,
                1,
                &mut summary,
            )
        };
        assert_eq!(status, CATALOG_OK);
        assert_eq!(summary.error, CATALOG_OK);
        assert_eq!(summary.content_record_count, 1);
        assert_eq!(summary.matched_content_record_count, 1);
        assert_eq!(summary.failing_record_index, usize::MAX);
        drop(name);
    }


    #[test]
    fn accepts_empty_content_catalog() {
        let result = verify_catalog(&[], &[]);
        assert_eq!(result.error, CATALOG_OK);
        assert_eq!(result.content_record_count, 0);
        assert_eq!(result.matched_content_record_count, 0);
    }
}
