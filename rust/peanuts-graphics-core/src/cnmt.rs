//! Bounded CNMT plaintext parser and stable C ABI.
//!
//! The parser is deliberately structural: decryption, ticket/rights resolution,
//! NCA signature checks, and CNMT digest verification remain separate gates.
//! The C ABI parser allocates no memory; safe Rust entry points return bounded,
//! owned values. No parser retains caller pointers.

use core::{mem, ptr, slice};

pub const CNMT_PARSE_OK: i32 = 0;
pub const CNMT_PARSE_INVALID_ARGUMENT: i32 = -1;
pub const CNMT_PARSE_FILE_TOO_LARGE: i32 = -2;
pub const CNMT_PARSE_HEADER_TOO_SMALL: i32 = -3;
pub const CNMT_PARSE_COUNT_OUT_OF_RANGE: i32 = -4;
pub const CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS: i32 = -5;
pub const CNMT_PARSE_OUTPUT_CAPACITY_TOO_SMALL: i32 = -6;
pub const CNMT_PARSE_ALLOCATION_FAILURE: i32 = -7;

pub const CNMT_HEADER_SIZE: usize = 0x20;
pub const CNMT_CONTENT_RECORD_SIZE: usize = 0x38;
pub const CNMT_CONTENT_META_RECORD_SIZE: usize = 0x10;
pub const CNMT_DIGEST_SIZE: usize = 0x20;
pub const CNMT_MAXIMUM_FILE_SIZE: usize = 16 * 1024 * 1024;
pub const CNMT_MAXIMUM_RECORD_COUNT: usize = 4096;

/// CNMT PackagedContentInfo::ContentType values. These are not the same
/// numeric enumeration as the NCA main-header ContentType field.
pub const CNMT_CONTENT_TYPE_META: u8 = 0;
pub const CNMT_CONTENT_TYPE_PROGRAM: u8 = 1;
pub const CNMT_CONTENT_TYPE_DATA: u8 = 2;
pub const CNMT_CONTENT_TYPE_CONTROL: u8 = 3;
pub const CNMT_CONTENT_TYPE_HTML_DOCUMENT: u8 = 4;
pub const CNMT_CONTENT_TYPE_LEGAL_INFORMATION: u8 = 5;
pub const CNMT_CONTENT_TYPE_DELTA_FRAGMENT: u8 = 6;

/// NCA main-header ContentType values (NCA header offset 0x205).
pub const NCA_CONTENT_TYPE_PROGRAM: u8 = 0;
pub const NCA_CONTENT_TYPE_META: u8 = 1;
pub const NCA_CONTENT_TYPE_CONTROL: u8 = 2;
pub const NCA_CONTENT_TYPE_MANUAL: u8 = 3;
pub const NCA_CONTENT_TYPE_DATA: u8 = 4;
pub const NCA_CONTENT_TYPE_PUBLIC_DATA: u8 = 5;

/// Maps only known CNMT-to-NCA content-type relationships. HtmlDocument and
/// LegalInformation both use the Manual NCA type; identifying the exact
/// subtype requires inspecting the contained filesystem. DeltaFragment is
/// intentionally left unmapped because it is not a directly mounted NCA
/// filesystem type in this runtime.
pub fn nca_content_type_matches_cnmt(cnmt_type: u8, nca_type: u8) -> bool {
    match cnmt_type {
        CNMT_CONTENT_TYPE_META => nca_type == NCA_CONTENT_TYPE_META,
        CNMT_CONTENT_TYPE_PROGRAM => nca_type == NCA_CONTENT_TYPE_PROGRAM,
        CNMT_CONTENT_TYPE_DATA => matches!(nca_type, NCA_CONTENT_TYPE_DATA | NCA_CONTENT_TYPE_PUBLIC_DATA),
        CNMT_CONTENT_TYPE_CONTROL => nca_type == NCA_CONTENT_TYPE_CONTROL,
        CNMT_CONTENT_TYPE_HTML_DOCUMENT | CNMT_CONTENT_TYPE_LEGAL_INFORMATION => {
            nca_type == NCA_CONTENT_TYPE_MANUAL
        }
        CNMT_CONTENT_TYPE_DELTA_FRAGMENT => false,
        _ => false,
    }
}



#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CnmtSummaryFfi {
    pub title_id: u64,
    pub version: u32,
    pub content_meta_type: u8,
    pub platform: u8,
    pub extended_header_size: u16,
    pub attributes: u8,
    pub reserved: [u8; 3],
    pub required_download_system_version: u32,
    pub content_count: usize,
    pub content_meta_count: usize,
    pub opaque_extended_data_bytes: usize,
    pub trailing_digest_present: u8,
    pub trailing_digest_verified: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CnmtContentRecordFfi {
    pub hash: [u8; 32],
    pub content_id: [u8; 16],
    pub size: u64,
    pub attributes: u8,
    pub content_type: u8,
    pub id_offset: u8,
    pub reserved: [u8; 5],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CnmtContentMetaRecordFfi {
    pub id: u64,
    pub version: u32,
    pub content_meta_type: u8,
    pub attributes: u8,
    pub reserved: [u8; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Layout {
    content_offset: usize,
    content_count: usize,
    meta_offset: usize,
    meta_count: usize,
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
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

fn read_u40(bytes: &[u8], offset: usize) -> u64 {
    let mut value = 0u64;
    for index in 0..5 {
        value |= u64::from(bytes[offset + index]) << (index * 8);
    }
    value
}

fn checked_layout(bytes: &[u8]) -> Result<(Layout, CnmtSummaryFfi), i32> {
    if bytes.len() > CNMT_MAXIMUM_FILE_SIZE {
        return Err(CNMT_PARSE_FILE_TOO_LARGE);
    }
    if bytes.len() < CNMT_HEADER_SIZE + CNMT_DIGEST_SIZE {
        return Err(CNMT_PARSE_HEADER_TOO_SMALL);
    }

    let content_count = usize::from(read_u16(bytes, 0x10));
    let meta_count = usize::from(read_u16(bytes, 0x12));
    if content_count > CNMT_MAXIMUM_RECORD_COUNT || meta_count > CNMT_MAXIMUM_RECORD_COUNT {
        return Err(CNMT_PARSE_COUNT_OUT_OF_RANGE);
    }

    let extended_header_size = usize::from(read_u16(bytes, 0x0e));
    let content_offset = CNMT_HEADER_SIZE
        .checked_add(extended_header_size)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    let content_bytes = content_count
        .checked_mul(CNMT_CONTENT_RECORD_SIZE)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    let meta_offset = content_offset
        .checked_add(content_bytes)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    let meta_bytes = meta_count
        .checked_mul(CNMT_CONTENT_META_RECORD_SIZE)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    let records_end = meta_offset
        .checked_add(meta_bytes)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    let digest_start = bytes
        .len()
        .checked_sub(CNMT_DIGEST_SIZE)
        .ok_or(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS)?;
    if records_end > digest_start {
        return Err(CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS);
    }

    let summary = CnmtSummaryFfi {
        title_id: read_u64(bytes, 0),
        version: read_u32(bytes, 8),
        content_meta_type: bytes[0x0c],
        platform: bytes[0x0d],
        extended_header_size: extended_header_size as u16,
        attributes: bytes[0x14],
        reserved: [0; 3],
        required_download_system_version: read_u32(bytes, 0x18),
        content_count,
        content_meta_count: meta_count,
        opaque_extended_data_bytes: digest_start - records_end,
        trailing_digest_present: 1,
        trailing_digest_verified: 0,
    };

    Ok((
        Layout {
            content_offset,
            content_count,
            meta_offset,
            meta_count,
        },
        summary,
    ))
}

/// Fully owned CNMT result for Rust callers. The trailing digest is present
/// in the input but is not considered verified by this structural parser.
/// The summary's verification flag remains clear until a digest-authenticated
/// loading path explicitly produces a `VerifiedCnmt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCnmt {
    pub summary: CnmtSummaryFfi,
    pub content_records: Vec<CnmtContentRecordFfi>,
    pub content_meta_records: Vec<CnmtContentMetaRecordFfi>,
}

/// Parses bounded plaintext CNMT bytes without crossing the C ABI or retaining
/// pointers into the source. Callers that need trusted metadata must verify the
/// trailing digest first, then set the summary's verified flag.
pub fn parse_cnmt(bytes: &[u8]) -> Result<ParsedCnmt, i32> {
    let (layout, summary) = checked_layout(bytes)?;

    let mut content_records = Vec::new();
    content_records
        .try_reserve_exact(layout.content_count)
        .map_err(|_| CNMT_PARSE_ALLOCATION_FAILURE)?;
    for index in 0..layout.content_count {
        let offset = layout.content_offset + index * CNMT_CONTENT_RECORD_SIZE;
        let mut record = CnmtContentRecordFfi::default();
        record.hash.copy_from_slice(&bytes[offset..offset + 32]);
        record
            .content_id
            .copy_from_slice(&bytes[offset + 0x20..offset + 0x30]);
        record.size = read_u40(bytes, offset + 0x30);
        record.attributes = bytes[offset + 0x35];
        record.content_type = bytes[offset + 0x36];
        record.id_offset = bytes[offset + 0x37];
        content_records.push(record);
    }

    let mut content_meta_records = Vec::new();
    content_meta_records
        .try_reserve_exact(layout.meta_count)
        .map_err(|_| CNMT_PARSE_ALLOCATION_FAILURE)?;
    for index in 0..layout.meta_count {
        let offset = layout.meta_offset + index * CNMT_CONTENT_META_RECORD_SIZE;
        content_meta_records.push(CnmtContentMetaRecordFfi {
            id: read_u64(bytes, offset),
            version: read_u32(bytes, offset + 8),
            content_meta_type: bytes[offset + 0x0c],
            attributes: bytes[offset + 0x0d],
            reserved: [0; 2],
        });
    }

    Ok(ParsedCnmt {
        summary,
        content_records,
        content_meta_records,
    })
}

/// Parses CNMT bytes into caller-owned arrays.
///
/// # Safety
/// The input must reference size readable bytes. Non-null output pointers must
/// reference aligned, writable objects/arrays for their declared capacities.
/// Output regions must not overlap one another or the input. These borrows are
/// used only during this call; no pointer is retained.
pub unsafe fn peanuts_cnmt_parse(
    bytes: *const u8,
    size: usize,
    summary: *mut CnmtSummaryFfi,
    content_records: *mut CnmtContentRecordFfi,
    content_capacity: usize,
    out_content_count: *mut usize,
    content_meta_records: *mut CnmtContentMetaRecordFfi,
    content_meta_capacity: usize,
    out_content_meta_count: *mut usize,
) -> i32 {
    if summary.is_null() || out_content_count.is_null() || out_content_meta_count.is_null() {
        return CNMT_PARSE_INVALID_ARGUMENT;
    }
    unsafe {
        ptr::write(summary, CnmtSummaryFfi::default());
        ptr::write(out_content_count, 0);
        ptr::write(out_content_meta_count, 0);
    }
    if bytes.is_null()
        || (content_capacity != 0 && content_records.is_null())
        || (content_meta_capacity != 0 && content_meta_records.is_null())
    {
        return CNMT_PARSE_INVALID_ARGUMENT;
    }
    if size > CNMT_MAXIMUM_FILE_SIZE {
        return CNMT_PARSE_FILE_TOO_LARGE;
    }
    let input = unsafe { slice::from_raw_parts(bytes, size) };
    let (layout, parsed_summary) = match checked_layout(input) {
        Ok(value) => value,
        Err(status) => return status,
    };

    unsafe {
        ptr::write(summary, parsed_summary);
        ptr::write(out_content_count, layout.content_count);
        ptr::write(out_content_meta_count, layout.meta_count);
    }

    if content_capacity < layout.content_count || content_meta_capacity < layout.meta_count {
        return CNMT_PARSE_OUTPUT_CAPACITY_TOO_SMALL;
    }

    for index in 0..layout.content_count {
        let offset = layout.content_offset + index * CNMT_CONTENT_RECORD_SIZE;
        let mut record = CnmtContentRecordFfi::default();
        record.hash.copy_from_slice(&input[offset..offset + 32]);
        record
            .content_id
            .copy_from_slice(&input[offset + 0x20..offset + 0x30]);
        record.size = read_u40(input, offset + 0x30);
        record.attributes = input[offset + 0x35];
        record.content_type = input[offset + 0x36];
        record.id_offset = input[offset + 0x37];
        unsafe {
            ptr::write(content_records.add(index), record);
        }
    }

    for index in 0..layout.meta_count {
        let offset = layout.meta_offset + index * CNMT_CONTENT_META_RECORD_SIZE;
        let record = CnmtContentMetaRecordFfi {
            id: read_u64(input, offset),
            version: read_u32(input, offset + 8),
            content_meta_type: input[offset + 0x0c],
            attributes: input[offset + 0x0d],
            reserved: [0; 2],
        };
        unsafe {
            ptr::write(content_meta_records.add(index), record);
        }
    }

    CNMT_PARSE_OK
}

/// Checks the public C layouts consumed by the Android/C++ compatibility layer.
pub fn abi_self_check() -> bool {
    mem::size_of::<CnmtSummaryFfi>() == 56
        && mem::size_of::<CnmtContentRecordFfi>() == 64
        && mem::size_of::<CnmtContentMetaRecordFfi>() == 16
}

const _: () = {
    assert!(mem::size_of::<CnmtSummaryFfi>() == 56);
    assert!(mem::size_of::<CnmtContentRecordFfi>() == 64);
    assert!(mem::size_of::<CnmtContentMetaRecordFfi>() == 16);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u40(bytes: &mut [u8], offset: usize, value: u64) {
        for index in 0..5 {
            bytes[offset + index] = (value >> (index * 8)) as u8;
        }
    }

    fn fixture() -> Vec<u8> {
        let header = CNMT_HEADER_SIZE;
        let extended = 0x0c;
        let content = CNMT_CONTENT_RECORD_SIZE;
        let meta = CNMT_CONTENT_META_RECORD_SIZE;
        let digest = CNMT_DIGEST_SIZE;
        let mut bytes = vec![0; header + extended + content + meta + 7 + digest];
        put_u64(&mut bytes, 0, 0x0100_abcd_1234_0000);
        put_u32(&mut bytes, 8, 42);
        bytes[0x0c] = 0x80;
        bytes[0x0d] = 1;
        put_u16(&mut bytes, 0x0e, extended as u16);
        put_u16(&mut bytes, 0x10, 1);
        put_u16(&mut bytes, 0x12, 1);
        bytes[0x14] = 3;
        put_u32(&mut bytes, 0x18, 0x1234_5678);
        put_u64(&mut bytes, 0x20, 0x0100_abcd_5678_0000);

        let content_offset = header + extended;
        for index in 0..32 {
            bytes[content_offset + index] = (index + 1) as u8;
        }
        for index in 0..16 {
            bytes[content_offset + 0x20 + index] = 0xa0 + index as u8;
        }
        put_u40(&mut bytes, content_offset + 0x30, 0x01_0203_0405);
        bytes[content_offset + 0x35] = 0x5a;
        bytes[content_offset + 0x36] = 1;
        bytes[content_offset + 0x37] = 2;

        let meta_offset = content_offset + content;
        put_u64(&mut bytes, meta_offset, 0x0100_abcd_9999_0000);
        put_u32(&mut bytes, meta_offset + 8, 7);
        bytes[meta_offset + 0x0c] = 0x81;
        bytes[meta_offset + 0x0d] = 2;
        bytes
    }

    #[test]
    fn parses_plaintext_cnmt_and_matches_cpp_record_contract() {
        let bytes = fixture();
        let mut summary = CnmtSummaryFfi::default();
        let mut content_count = 0;
        let mut meta_count = 0;
        let status = unsafe {
            peanuts_cnmt_parse(
                bytes.as_ptr(),
                bytes.len(),
                &mut summary,
                core::ptr::null_mut(),
                0,
                &mut content_count,
                core::ptr::null_mut(),
                0,
                &mut meta_count,
            )
        };
        assert_eq!(status, CNMT_PARSE_OUTPUT_CAPACITY_TOO_SMALL);
        assert_eq!(content_count, 1);
        assert_eq!(meta_count, 1);
        assert_eq!(summary.title_id, 0x0100_abcd_1234_0000);
        assert_eq!(summary.version, 42);
        assert_eq!(summary.content_meta_type, 0x80);
        assert_eq!(summary.platform, 1);
        assert_eq!(summary.extended_header_size, 0x0c);
        assert_eq!(summary.content_count, 1);
        assert_eq!(summary.content_meta_count, 1);
        assert_eq!(summary.opaque_extended_data_bytes, 7);
        assert_eq!(summary.trailing_digest_present, 1);
        assert_eq!(summary.trailing_digest_verified, 0);

        let mut content = vec![CnmtContentRecordFfi::default(); content_count];
        let mut metadata = vec![CnmtContentMetaRecordFfi::default(); meta_count];
        let status = unsafe {
            peanuts_cnmt_parse(
                bytes.as_ptr(),
                bytes.len(),
                &mut summary,
                content.as_mut_ptr(),
                content.len(),
                &mut content_count,
                metadata.as_mut_ptr(),
                metadata.len(),
                &mut meta_count,
            )
        };
        assert_eq!(status, CNMT_PARSE_OK);
        assert_eq!(content[0].size, 0x01_0203_0405);
        assert_eq!(content[0].content_id[0], 0xa0);
        assert_eq!(content[0].content_id[15], 0xaf);
        assert_eq!(content[0].attributes, 0x5a);
        assert_eq!(content[0].content_type, 1);
        assert_eq!(content[0].id_offset, 2);
        assert_eq!(metadata[0].id, 0x0100_abcd_9999_0000);
        assert_eq!(metadata[0].version, 7);
        assert_eq!(metadata[0].content_meta_type, 0x81);
        assert_eq!(metadata[0].attributes, 2);
    }

    #[test]
    fn rejects_bad_layout_transactionally() {
        let mut bytes = fixture();
        put_u16(&mut bytes, 0x0e, u16::MAX);
        let mut summary = CnmtSummaryFfi {
            title_id: 99,
            ..CnmtSummaryFfi::default()
        };
        let mut content_count = 99;
        let mut meta_count = 99;
        let status = unsafe {
            peanuts_cnmt_parse(
                bytes.as_ptr(),
                bytes.len(),
                &mut summary,
                core::ptr::null_mut(),
                0,
                &mut content_count,
                core::ptr::null_mut(),
                0,
                &mut meta_count,
            )
        };
        assert_eq!(status, CNMT_PARSE_LAYOUT_OUT_OF_BOUNDS);
        assert_eq!(summary, CnmtSummaryFfi::default());
        assert_eq!(content_count, 0);
        assert_eq!(meta_count, 0);
    }


    #[test]
    fn maps_cnmt_content_types_to_distinct_nca_header_values() {
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_META, NCA_CONTENT_TYPE_META));
        assert!(!nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_META, CNMT_CONTENT_TYPE_META));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_PROGRAM, NCA_CONTENT_TYPE_PROGRAM));
        assert!(!nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_PROGRAM, CNMT_CONTENT_TYPE_PROGRAM));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_DATA, NCA_CONTENT_TYPE_DATA));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_DATA, NCA_CONTENT_TYPE_PUBLIC_DATA));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_CONTROL, NCA_CONTENT_TYPE_CONTROL));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_HTML_DOCUMENT, NCA_CONTENT_TYPE_MANUAL));
        assert!(nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_LEGAL_INFORMATION, NCA_CONTENT_TYPE_MANUAL));
        assert!(!nca_content_type_matches_cnmt(CNMT_CONTENT_TYPE_DELTA_FRAGMENT, NCA_CONTENT_TYPE_DATA));
    }

    #[test]
    fn rejects_short_and_oversized_files() {
        let short = [0u8; CNMT_HEADER_SIZE];
        let mut summary = CnmtSummaryFfi::default();
        let mut content_count = 0;
        let mut meta_count = 0;
        let short_status = unsafe {
            peanuts_cnmt_parse(
                short.as_ptr(),
                short.len(),
                &mut summary,
                core::ptr::null_mut(),
                0,
                &mut content_count,
                core::ptr::null_mut(),
                0,
                &mut meta_count,
            )
        };
        assert_eq!(short_status, CNMT_PARSE_HEADER_TOO_SMALL);

        let oversized = vec![0u8; CNMT_MAXIMUM_FILE_SIZE + 1];
        let oversized_status = unsafe {
            peanuts_cnmt_parse(
                oversized.as_ptr(),
                oversized.len(),
                &mut summary,
                core::ptr::null_mut(),
                0,
                &mut content_count,
                core::ptr::null_mut(),
                0,
                &mut meta_count,
            )
        };
        assert_eq!(oversized_status, CNMT_PARSE_FILE_TOO_LARGE);
    }

    #[test]
    fn capacity_failure_does_not_partially_write_records() {
        let bytes = fixture();
        let mut summary = CnmtSummaryFfi::default();
        let mut output = [CnmtContentRecordFfi {
            attributes: 0xee,
            ..CnmtContentRecordFfi::default()
        }; 1];
        let mut content_count = 0;
        let mut meta_count = 0;
        let status = unsafe {
            peanuts_cnmt_parse(
                bytes.as_ptr(),
                bytes.len(),
                &mut summary,
                output.as_mut_ptr(),
                0,
                &mut content_count,
                core::ptr::null_mut(),
                0,
                &mut meta_count,
            )
        };
        assert_eq!(status, CNMT_PARSE_OUTPUT_CAPACITY_TOO_SMALL);
        assert_eq!(output[0].attributes, 0xee);
    }
}
