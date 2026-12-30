//! Rust-owned verifier for NCA HierarchicalSha256Hash sections.
//! Storage reads use a narrow host callback; SHA-256 is computed in Rust.
use core::{ffi::c_void, mem, ptr};

pub use crate::nca_main_header::NcaFileSystemInfoFfi;

const FS_HEADER_SIZE: usize = 0x200;
const HASH_SIZE: usize = 0x20;
const SECTOR_SIZE: u64 = 0x200;
const MAX_HASH_BLOCK_SIZE: u32 = 1024 * 1024;
const EXPECTED_LAYER_COUNT: u32 = 2;
const HASH_TYPE_HIERARCHICAL_SHA256: u8 = 2;
const ENCRYPTION_NONE: u8 = 1;
const ENCRYPTION_AES_CTR: u8 = 3;
const ERROR_NONE: i32 = 0;
const ERROR_INVALID_INPUT: i32 = 1;
const ERROR_HEADER_TOO_SMALL: i32 = 2;
const ERROR_INVALID_SECTION_RANGE: i32 = 3;
const ERROR_SECTION_OUT_OF_BOUNDS: i32 = 4;
const ERROR_INVALID_FILE_SYSTEM_TYPE: i32 = 5;
const ERROR_UNSUPPORTED_HASH_TYPE: i32 = 6;
const ERROR_UNSUPPORTED_ENCRYPTION_TYPE: i32 = 7;
const ERROR_UNSUPPORTED_STORAGE_TRANSFORM: i32 = 10;
const ERROR_INVALID_LAYER_COUNT: i32 = 11;
const ERROR_INVALID_BLOCK_SIZE: i32 = 12;
const ERROR_INVALID_REGION: i32 = 13;
const ERROR_REGIONS_OVERLAP: i32 = 14;
const ERROR_HASH_REGION_TOO_LARGE: i32 = 15;
const ERROR_HASH_REGION_TOO_SMALL: i32 = 16;
const ERROR_ALLOCATION_FAILURE: i32 = 17;
const ERROR_SOURCE_READ_FAILURE: i32 = 18;
const ERROR_MASTER_HASH_MISMATCH: i32 = 19;
const ERROR_DATA_HASH_MISMATCH: i32 = 20;
const NO_MISMATCH: u64 = u64::MAX;
const DIAGNOSTIC_LAYOUT_AVAILABLE: u32 = 1 << 0;
const DIAGNOSTIC_MASTER_HASHES_AVAILABLE: u32 = 1 << 1;

/// Append-only diagnostic fields; the original 48-byte prefix is unchanged.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NcaSectionIntegrityResultFfi {
    pub error: i32,
    pub reserved: u32,
    pub blocks_verified: u64,
    pub mismatch_block_index: u64,
    pub section_offset_bytes: u64,
    pub data_offset_bytes: u64,
    pub data_size_bytes: u64,
    pub hash_region_offset_bytes: u64,
    pub hash_region_size_bytes: u64,
    pub expected_master_hash: [u8; HASH_SIZE],
    pub calculated_master_hash: [u8; HASH_SIZE],
    pub diagnostic_flags: u32,
    pub reserved_diagnostics: u32,
}

impl Default for NcaSectionIntegrityResultFfi {
    fn default() -> Self {
        Self {
            error: ERROR_NONE,
            reserved: 0,
            blocks_verified: 0,
            mismatch_block_index: NO_MISMATCH,
            section_offset_bytes: 0,
            data_offset_bytes: 0,
            data_size_bytes: 0,
            hash_region_offset_bytes: 0,
            hash_region_size_bytes: 0,
            expected_master_hash: [0; HASH_SIZE],
            calculated_master_hash: [0; HASH_SIZE],
            diagnostic_flags: 0,
            reserved_diagnostics: 0,
        }
    }
}

type ReadAtFn = unsafe extern "C" fn(
    context: *mut c_void,
    offset: u64,
    destination: *mut u8,
    size: usize,
) -> u8;

#[derive(Clone, Copy)]
struct Region {
    offset: u64,
    size: u64,
    end: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    section_offset: u64,
    hash_offset: u64,
    data_offset: u64,
    hash_size: usize,
    data_size: u64,
    block_size: usize,
    block_count: u64,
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
        bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3],
        bytes[offset + 4], bytes[offset + 5], bytes[offset + 6], bytes[offset + 7],
    ])
}

fn parse_region(header: &[u8], index: usize) -> Result<Region, i32> {
    let offset = 0x30 + index * 0x10;
    let region_offset = read_u64(header, offset);
    let size = read_u64(header, offset + 8);
    let end = region_offset.checked_add(size).ok_or(ERROR_INVALID_REGION)?;
    if size == 0 || region_offset > i64::MAX as u64 || size > i64::MAX as u64 {
        return Err(ERROR_INVALID_REGION);
    }
    Ok(Region { offset: region_offset, size, end })
}

fn parse_layout(
    header: &[u8],
    fs_info: NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    aes_ctr_plaintext_reads: bool,
) -> Result<Layout, i32> {
    if header.len() < FS_HEADER_SIZE {
        return Err(ERROR_HEADER_TOO_SMALL);
    }
    if header[2] > 1 {
        return Err(ERROR_INVALID_FILE_SYSTEM_TYPE);
    }
    if header[3] != HASH_TYPE_HIERARCHICAL_SHA256 {
        return Err(ERROR_UNSUPPORTED_HASH_TYPE);
    }
    if aes_ctr_plaintext_reads {
        if header[4] != ENCRYPTION_AES_CTR {
            return Err(ERROR_UNSUPPORTED_ENCRYPTION_TYPE);
        }
    } else if header[4] != ENCRYPTION_NONE {
        return Err(ERROR_UNSUPPORTED_ENCRYPTION_TYPE);
    }

    // These layouts require transformation before hierarchical hashing. This
    // implementation intentionally accepts only contiguous, untransformed data.
    if header[0x05] != 0
        || read_u64(header, 0x108) != 0
        || read_u64(header, 0x128) != 0
        || read_u16(header, 0x170) != 0
        || read_u64(header, 0x148) != 0
        || read_u64(header, 0x150) != 0
        || read_u64(header, 0x178) != 0
        || read_u64(header, 0x180) != 0
    {
        return Err(ERROR_UNSUPPORTED_STORAGE_TRANSFORM);
    }

    let start_sector = u64::from(fs_info.start_sector);
    let end_sector = u64::from(fs_info.end_sector);
    if start_sector == 0 || end_sector <= start_sector {
        return Err(ERROR_INVALID_SECTION_RANGE);
    }
    let section_offset = start_sector.checked_mul(SECTOR_SIZE)
        .ok_or(ERROR_SECTION_OUT_OF_BOUNDS)?;
    let section_size = (end_sector - start_sector).checked_mul(SECTOR_SIZE)
        .ok_or(ERROR_SECTION_OUT_OF_BOUNDS)?;
    let section_end = section_offset.checked_add(section_size)
        .ok_or(ERROR_SECTION_OUT_OF_BOUNDS)?;
    if section_end > nca_entry_size {
        return Err(ERROR_SECTION_OUT_OF_BOUNDS);
    }

    let block_size_u32 = read_u32(header, 0x28);
    if block_size_u32 == 0
        || !block_size_u32.is_power_of_two()
        || block_size_u32 < HASH_SIZE as u32
        || block_size_u32 > MAX_HASH_BLOCK_SIZE
        || block_size_u32 % HASH_SIZE as u32 != 0
    {
        return Err(ERROR_INVALID_BLOCK_SIZE);
    }
    if read_u32(header, 0x2c) != EXPECTED_LAYER_COUNT {
        return Err(ERROR_INVALID_LAYER_COUNT);
    }

    let hash_region = parse_region(header, 0)?;
    let data_region = parse_region(header, 1)?;
    if hash_region.end > section_size || data_region.end > section_size {
        return Err(ERROR_INVALID_REGION);
    }
    if hash_region.offset < data_region.end && data_region.offset < hash_region.end {
        return Err(ERROR_REGIONS_OVERLAP);
    }

    let block_size = block_size_u32 as usize;
    if hash_region.size > u64::from(block_size_u32) {
        return Err(ERROR_HASH_REGION_TOO_LARGE);
    }
    if hash_region.size % HASH_SIZE as u64 != 0 {
        return Err(ERROR_INVALID_REGION);
    }

    let block_count = data_region.size / u64::from(block_size_u32)
        + if data_region.size % u64::from(block_size_u32) != 0 { 1 } else { 0 };
    let required_hash_bytes = block_count.checked_mul(HASH_SIZE as u64)
        .ok_or(ERROR_HASH_REGION_TOO_SMALL)?;
    if required_hash_bytes > hash_region.size {
        return Err(ERROR_HASH_REGION_TOO_SMALL);
    }

    let hash_offset = section_offset.checked_add(hash_region.offset)
        .ok_or(ERROR_INVALID_REGION)?;
    let data_offset = section_offset.checked_add(data_region.offset)
        .ok_or(ERROR_INVALID_REGION)?;
    let hash_size = usize::try_from(hash_region.size).map_err(|_| ERROR_INVALID_REGION)?;

    Ok(Layout {
        section_offset,
        hash_offset,
        data_offset,
        hash_size,
        data_size: data_region.size,
        block_size,
        block_count,
    })
}

fn failure(error: i32, blocks_verified: u64, mismatch_block_index: u64) -> NcaSectionIntegrityResultFfi {
    NcaSectionIntegrityResultFfi {
        error,
        blocks_verified,
        mismatch_block_index,
        ..NcaSectionIntegrityResultFfi::default()
    }
}

fn attach_layout(
    mut result: NcaSectionIntegrityResultFfi,
    layout: &Layout,
) -> NcaSectionIntegrityResultFfi {
    result.section_offset_bytes = layout.section_offset;
    result.hash_region_offset_bytes = layout.hash_offset;
    result.hash_region_size_bytes = layout.hash_size as u64;
    result.data_offset_bytes = layout.data_offset;
    result.data_size_bytes = layout.data_size;
    result.diagnostic_flags |= DIAGNOSTIC_LAYOUT_AVAILABLE;
    result
}

fn attach_master_hashes(
    mut result: NcaSectionIntegrityResultFfi,
    expected: &[u8; HASH_SIZE],
    calculated: &[u8; HASH_SIZE],
) -> NcaSectionIntegrityResultFfi {
    result.expected_master_hash = *expected;
    result.calculated_master_hash = *calculated;
    result.diagnostic_flags |= DIAGNOSTIC_MASTER_HASHES_AVAILABLE;
    result
}

fn constant_time_equal(lhs: &[u8; HASH_SIZE], rhs: &[u8]) -> bool {
    if rhs.len() != HASH_SIZE {
        return false;
    }
    let mut difference = 0u8;
    for index in 0..HASH_SIZE {
        difference |= lhs[index] ^ rhs[index];
    }
    difference == 0
}

fn hash(bytes: &[u8]) -> [u8; HASH_SIZE] {
    crate::sha256::digest(bytes)
}

fn verify_inner_with_reader<F>(
    header: &[u8],
    fs_info: NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    mut read_exact: F,
    aes_ctr_plaintext_reads: bool,
) -> NcaSectionIntegrityResultFfi
where
    F: FnMut(u64, &mut [u8]) -> bool,
{
    let layout = match parse_layout(header, fs_info, nca_entry_size, aes_ctr_plaintext_reads) {
        Ok(value) => value,
        Err(error) => return failure(error, 0, NO_MISMATCH),
    };

    let mut hash_bytes = Vec::new();
    if hash_bytes.try_reserve_exact(layout.hash_size).is_err() {
        return attach_layout(failure(ERROR_ALLOCATION_FAILURE, 0, NO_MISMATCH), &layout);
    }
    hash_bytes.resize(layout.hash_size, 0);

    let mut block_bytes = Vec::new();
    if block_bytes.try_reserve_exact(layout.block_size).is_err() {
        return attach_layout(failure(ERROR_ALLOCATION_FAILURE, 0, NO_MISMATCH), &layout);
    }
    block_bytes.resize(layout.block_size, 0);

    if !read_exact(layout.hash_offset, &mut hash_bytes) {
        return attach_layout(failure(ERROR_SOURCE_READ_FAILURE, 0, NO_MISMATCH), &layout);
    }

    let calculated_master_hash = hash(&hash_bytes);
    let mut expected_master_hash = [0u8; HASH_SIZE];
    expected_master_hash.copy_from_slice(&header[0x08..0x28]);
    let with_master_diagnostics = |result| {
        attach_master_hashes(
            attach_layout(result, &layout),
            &expected_master_hash,
            &calculated_master_hash,
        )
    };
    if !constant_time_equal(&calculated_master_hash, &expected_master_hash) {
        return with_master_diagnostics(failure(ERROR_MASTER_HASH_MISMATCH, 0, NO_MISMATCH));
    }

    let mut blocks_verified = 0u64;
    for block_index in 0..layout.block_count {
        let block_offset = match block_index.checked_mul(layout.block_size as u64) {
            Some(value) => value,
            None => return with_master_diagnostics(failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH)),
        };
        let absolute_block_offset = match layout.data_offset.checked_add(block_offset) {
            Some(value) => value,
            None => return with_master_diagnostics(failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH)),
        };
        let remaining = layout.data_size - block_offset;
        let current_size = core::cmp::min(remaining, layout.block_size as u64) as usize;
        if !read_exact(absolute_block_offset, &mut block_bytes[..current_size]) {
            return with_master_diagnostics(failure(ERROR_SOURCE_READ_FAILURE, blocks_verified, NO_MISMATCH));
        }

        let calculated_hash = hash(&block_bytes[..current_size]);
        let expected_offset = match usize::try_from(block_index)
            .ok()
            .and_then(|index| index.checked_mul(HASH_SIZE))
        {
            Some(value) => value,
            None => return with_master_diagnostics(failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH)),
        };
        let expected_end = match expected_offset.checked_add(HASH_SIZE) {
            Some(value) => value,
            None => return with_master_diagnostics(failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH)),
        };
        if expected_end > hash_bytes.len()
            || !constant_time_equal(&calculated_hash, &hash_bytes[expected_offset..expected_end])
        {
            return with_master_diagnostics(failure(ERROR_DATA_HASH_MISMATCH, blocks_verified, block_index));
        }
        blocks_verified += 1;
    }

    with_master_diagnostics(failure(ERROR_NONE, blocks_verified, NO_MISMATCH))
}

/// Verify a HierarchicalSha256Hash section through a section-relative source.
///
/// plaintext_section must expose exactly the selected NCA filesystem section
/// at offset zero. It may be a plain source or a decrypting view such as
/// NcaCtrSectionSource. The source must remain stable for this synchronous call.
pub fn verify_nca_section_integrity_from_source(
    fs_header: &[u8],
    fs_info: NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    plaintext_section: &dyn crate::package::ReadAt,
    aes_ctr_plaintext_reads: bool,
) -> NcaSectionIntegrityResultFfi {
    if fs_header.len() < FS_HEADER_SIZE {
        return failure(ERROR_HEADER_TOO_SMALL, 0, NO_MISMATCH);
    }

    let start_sector = u64::from(fs_info.start_sector);
    let end_sector = u64::from(fs_info.end_sector);
    if start_sector == 0 || end_sector <= start_sector {
        return failure(ERROR_INVALID_SECTION_RANGE, 0, NO_MISMATCH);
    }

    let section_offset = match start_sector.checked_mul(SECTOR_SIZE) {
        Some(value) => value,
        None => return failure(ERROR_SECTION_OUT_OF_BOUNDS, 0, NO_MISMATCH),
    };
    let section_size = match (end_sector - start_sector).checked_mul(SECTOR_SIZE) {
        Some(value) => value,
        None => return failure(ERROR_SECTION_OUT_OF_BOUNDS, 0, NO_MISMATCH),
    };
    let section_end = match section_offset.checked_add(section_size) {
        Some(value) => value,
        None => return failure(ERROR_SECTION_OUT_OF_BOUNDS, 0, NO_MISMATCH),
    };
    if section_end > nca_entry_size {
        return failure(ERROR_SECTION_OUT_OF_BOUNDS, 0, NO_MISMATCH);
    }

    if !plaintext_section.is_stable() || plaintext_section.len() != section_size {
        return failure(ERROR_SOURCE_READ_FAILURE, 0, NO_MISMATCH);
    }

    // The Rust-native path reads through the safe ReadAt trait directly.
    // Absolute NCA offsets are translated to this section-relative view.
    let result = verify_inner_with_reader(
        &fs_header[..FS_HEADER_SIZE],
        fs_info,
        nca_entry_size,
        |absolute_offset, destination| {
            let Some(relative_offset) = absolute_offset.checked_sub(section_offset) else {
                return false;
            };
            plaintext_section
                .read_exact_at(relative_offset, destination, section_size)
                .is_ok()
        },
        aes_ctr_plaintext_reads,
    );

    if !plaintext_section.is_stable() || plaintext_section.len() != section_size {
        return failure(
            ERROR_SOURCE_READ_FAILURE,
            result.blocks_verified,
            result.mismatch_block_index,
        );
    }
    result
}

/// Verify a contiguous NCA HierarchicalSha256Hash section.
///
/// # Safety
/// The header and filesystem-info pointers must reference readable storage for
/// their declared sizes. The callback must read the requested absolute NCA
/// range completely into the destination, and all borrowed memory must remain
/// valid for the duration of this call. output must be writable.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_section_integrity_verify(
    fs_header: *const u8,
    fs_header_size: usize,
    fs_info: *const NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    read_at: Option<ReadAtFn>,
    read_context: *mut c_void,
    aes_ctr_plaintext_reads: u8,
    output: *mut NcaSectionIntegrityResultFfi,
) -> i32 {
    if output.is_null() {
        return ERROR_INVALID_INPUT;
    }
    unsafe { ptr::write(output, NcaSectionIntegrityResultFfi::default()) };

    if fs_header.is_null() || fs_info.is_null() {
        let result = failure(ERROR_INVALID_INPUT, 0, NO_MISMATCH);
        unsafe { ptr::write(output, result) };
        return result.error;
    }
    let Some(callback) = read_at else {
        let result = failure(ERROR_INVALID_INPUT, 0, NO_MISMATCH);
        unsafe { ptr::write(output, result) };
        return result.error;
    };
    if fs_header_size < FS_HEADER_SIZE {
        let result = failure(ERROR_HEADER_TOO_SMALL, 0, NO_MISMATCH);
        unsafe { ptr::write(output, result) };
        return result.error;
    }

    let header = unsafe { core::slice::from_raw_parts(fs_header, FS_HEADER_SIZE) };
    let info = unsafe { ptr::read(fs_info) };
    let result = verify_inner_with_reader(
        header,
        info,
        nca_entry_size,
        |offset, destination| unsafe {
            callback(
                read_context,
                offset,
                destination.as_mut_ptr(),
                destination.len(),
            ) != 0
        },
        aes_ctr_plaintext_reads != 0,
    );
    unsafe { ptr::write(output, result) };
    result.error
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && mem::size_of::<NcaFileSystemInfoFfi>() == 16
        && mem::offset_of!(NcaFileSystemInfoFfi, start_sector) == 0
        && mem::offset_of!(NcaFileSystemInfoFfi, end_sector) == 4
        && mem::offset_of!(NcaFileSystemInfoFfi, hash_sectors) == 8
        && mem::offset_of!(NcaFileSystemInfoFfi, reserved) == 12
        && mem::size_of::<NcaSectionIntegrityResultFfi>() == 136
        && mem::offset_of!(NcaSectionIntegrityResultFfi, error) == 0
        && mem::offset_of!(NcaSectionIntegrityResultFfi, blocks_verified) == 8
        && mem::offset_of!(NcaSectionIntegrityResultFfi, mismatch_block_index) == 16
        && mem::offset_of!(NcaSectionIntegrityResultFfi, section_offset_bytes) == 24
        && mem::offset_of!(NcaSectionIntegrityResultFfi, data_offset_bytes) == 32
        && mem::offset_of!(NcaSectionIntegrityResultFfi, data_size_bytes) == 40
        && mem::offset_of!(NcaSectionIntegrityResultFfi, hash_region_offset_bytes) == 48
        && mem::offset_of!(NcaSectionIntegrityResultFfi, expected_master_hash) == 64
        && mem::offset_of!(NcaSectionIntegrityResultFfi, calculated_master_hash) == 96
        && mem::offset_of!(NcaSectionIntegrityResultFfi, diagnostic_flags) == 128
        && mem::offset_of!(NcaSectionIntegrityResultFfi, reserved_diagnostics) == 132
        && HASH_SIZE == 32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SliceSource;

    fn valid_header() -> [u8; FS_HEADER_SIZE] {
        let mut h = [0u8; FS_HEADER_SIZE];
        h[2] = 1;
        h[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        h[4] = ENCRYPTION_NONE;
        h[0x28..0x2c].copy_from_slice(&0x400u32.to_le_bytes());
        h[0x2c..0x30].copy_from_slice(&EXPECTED_LAYER_COUNT.to_le_bytes());
        h[0x30..0x38].copy_from_slice(&0x200u64.to_le_bytes());
        h[0x38..0x40].copy_from_slice(&0x60u64.to_le_bytes());
        h[0x40..0x48].copy_from_slice(&0x1000u64.to_le_bytes());
        h[0x48..0x50].copy_from_slice(&0x805u64.to_le_bytes());
        h
    }

    #[test]
    fn parses_bounded_section_layout_and_partial_final_block() {
        let header = valid_header();
        let info = NcaFileSystemInfoFfi { start_sector: 6, end_sector: 6 + 0x5000 / 0x200, hash_sectors: 0, reserved: 0 };
        let layout = parse_layout(&header, info, 0xC00 + 0x5000, false).unwrap();
        assert_eq!(layout.section_offset, 0xC00);
        assert_eq!(layout.hash_offset, 0xE00);
        assert_eq!(layout.data_offset, 0x1C00);
        assert_eq!(layout.block_count, 3);
    }

    #[test]
    fn rejects_invalid_or_unsupported_header_modes() {
        let header = valid_header();
        let info = NcaFileSystemInfoFfi { start_sector: 6, end_sector: 46, hash_sectors: 0, reserved: 0 };
        assert_eq!(parse_layout(&header[..0x1ff], info, 0x10000, false), Err(ERROR_HEADER_TOO_SMALL));
        let mut malformed = header;
        malformed[3] = 7;
        assert_eq!(parse_layout(&malformed, info, 0x10000, false), Err(ERROR_UNSUPPORTED_HASH_TYPE));
        malformed = header;
        malformed[4] = ENCRYPTION_AES_CTR;
        assert_eq!(parse_layout(&malformed, info, 0x10000, false), Err(ERROR_UNSUPPORTED_ENCRYPTION_TYPE));
        assert_eq!(parse_layout(&malformed, info, 0x10000, true).unwrap().block_count, 3);
    }

    #[test]
    fn rejects_overflow_out_of_bounds_and_overlap() {
        let mut header = valid_header();
        let info = NcaFileSystemInfoFfi { start_sector: u32::MAX, end_sector: u32::MAX, hash_sectors: 0, reserved: 0 };
        assert_eq!(parse_layout(&header, info, u64::MAX, false), Err(ERROR_INVALID_SECTION_RANGE));
        let info = NcaFileSystemInfoFfi { start_sector: 6, end_sector: 46, hash_sectors: 0, reserved: 0 };
        assert_eq!(parse_layout(&header, info, 0x1000, false), Err(ERROR_SECTION_OUT_OF_BOUNDS));
        header[0x40..0x48].copy_from_slice(&0x208u64.to_le_bytes());
        assert_eq!(parse_layout(&header, info, 0x10000, false), Err(ERROR_REGIONS_OVERLAP));
    }

    #[test]
    fn rejects_invalid_block_size_and_unsupported_transforms() {
        let mut header = valid_header();
        let info = NcaFileSystemInfoFfi { start_sector: 6, end_sector: 46, hash_sectors: 0, reserved: 0 };
        header[0x28..0x2c].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_layout(&header, info, 0x10000, false), Err(ERROR_INVALID_BLOCK_SIZE));
        header = valid_header();
        header[0x05] = 1;
        assert_eq!(parse_layout(&header, info, 0x10000, false), Err(ERROR_UNSUPPORTED_STORAGE_TRANSFORM));
    }

    #[test]
    fn digest_comparison_checks_all_bytes() {
        let expected = [0x5au8; HASH_SIZE];
        assert!(constant_time_equal(&expected, &expected));
        for index in 0..HASH_SIZE {
            let mut changed = expected;
            changed[index] ^= 1;
            assert!(!constant_time_equal(&expected, &changed));
        }
    }

    fn read_memory(bytes: &[u8], offset: u64, destination: &mut [u8]) -> bool {
        let Ok(start) = usize::try_from(offset) else {
            return false;
        };
        let Some(end) = start.checked_add(destination.len()) else {
            return false;
        };
        let Some(source) = bytes.get(start..end) else {
            return false;
        };
        destination.copy_from_slice(source);
        true
    }

    fn valid_section_fixture() -> (
        [u8; FS_HEADER_SIZE],
        NcaFileSystemInfoFfi,
        Vec<u8>,
        Layout,
    ) {
        let mut header = valid_header();
        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 46,
            hash_sectors: 0,
            reserved: 0,
        };
        let entry_size = 0xC00 + 0x5000;
        let layout = parse_layout(&header, info, entry_size, false).unwrap();
        let mut storage = vec![0u8; entry_size as usize];

        let data_start = layout.data_offset as usize;
        let data_len = layout.data_size as usize;
        for (index, byte) in storage[data_start..data_start + data_len]
            .iter_mut()
            .enumerate()
        {
            *byte = (index.wrapping_mul(37).wrapping_add(11) & 0xff) as u8;
        }

        let hash_start = layout.hash_offset as usize;
        for block_index in 0..layout.block_count {
            let block_offset = block_index as usize * layout.block_size;
            let current_size = core::cmp::min(
                layout.data_size - block_offset as u64,
                layout.block_size as u64,
            ) as usize;
            let digest = crate::sha256::digest(
                &storage[data_start + block_offset..data_start + block_offset + current_size],
            );
            let digest_start = hash_start + block_index as usize * HASH_SIZE;
            storage[digest_start..digest_start + HASH_SIZE].copy_from_slice(&digest);
        }

        let master_digest = crate::sha256::digest(
            &storage[hash_start..hash_start + layout.hash_size],
        );
        header[0x08..0x28].copy_from_slice(&master_digest);
        (header, info, storage, layout)
    }

    #[test]
    fn verifies_master_and_data_hashes_using_rust_sha256() {
        let (header, info, mut storage, layout) = valid_section_fixture();
        let result = verify_inner_with_reader(
            &header,
            info,
            0xC00 + 0x5000,
            |offset, destination| read_memory(&storage, offset, destination),
            false,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, layout.block_count);
        assert_eq!(result.mismatch_block_index, NO_MISMATCH);
        assert_eq!(result.section_offset_bytes, layout.section_offset);
        assert_eq!(result.hash_region_offset_bytes, layout.hash_offset);
        assert_eq!(result.hash_region_size_bytes, layout.hash_size as u64);
        assert_eq!(result.data_offset_bytes, layout.data_offset);
        assert_eq!(result.data_size_bytes, layout.data_size);
        assert_eq!(result.expected_master_hash, header[0x08..0x28]);
        assert_eq!(result.calculated_master_hash, header[0x08..0x28]);
        assert_eq!(
            result.diagnostic_flags,
            DIAGNOSTIC_LAYOUT_AVAILABLE | DIAGNOSTIC_MASTER_HASHES_AVAILABLE,
        );
    }

    #[test]
    fn rejects_master_and_data_hash_mismatches() {
        let (mut header, info, mut storage, _) = valid_section_fixture();
        header[0x08] ^= 1;
        let master_failure = verify_inner_with_reader(
            &header,
            info,
            0xC00 + 0x5000,
            |offset, destination| read_memory(&storage, offset, destination),
            false,
        );
        assert_eq!(master_failure.error, ERROR_MASTER_HASH_MISMATCH);
        assert_eq!(master_failure.blocks_verified, 0);
        assert_eq!(master_failure.section_offset_bytes, 0xC00);
        assert_eq!(master_failure.hash_region_offset_bytes, 0xE00);
        assert_eq!(master_failure.hash_region_size_bytes, 0x60);
        assert_eq!(master_failure.data_offset_bytes, 0x1C00);
        assert_eq!(master_failure.data_size_bytes, 0x805);
        assert_ne!(master_failure.expected_master_hash, master_failure.calculated_master_hash);
        assert_eq!(
            master_failure.diagnostic_flags,
            DIAGNOSTIC_LAYOUT_AVAILABLE | DIAGNOSTIC_MASTER_HASHES_AVAILABLE,
        );

        let (header, info, mut storage, layout) = valid_section_fixture();
        storage[layout.data_offset as usize] ^= 0x80;
        let data_failure = verify_inner_with_reader(
            &header,
            info,
            0xC00 + 0x5000,
            |offset, destination| read_memory(&storage, offset, destination),
            false,
        );
        assert_eq!(data_failure.error, ERROR_DATA_HASH_MISMATCH);
        assert_eq!(data_failure.mismatch_block_index, 0);
        assert_eq!(data_failure.blocks_verified, 0);
        assert_eq!(data_failure.hash_region_offset_bytes, layout.hash_offset);
        assert_eq!(data_failure.hash_region_size_bytes, layout.hash_size as u64);
        assert_eq!(data_failure.expected_master_hash, header[0x08..0x28]);
        assert_eq!(data_failure.calculated_master_hash, header[0x08..0x28]);
    }

    #[test]
    fn verifies_hash_tree_through_section_relative_read_at_source() {
        let (header, info, storage, layout) = valid_section_fixture();
        let section_start = layout.section_offset as usize;
        let section_end = section_start + 0x5000;
        let source = SliceSource::new(&storage[section_start..section_end]);

        let result = verify_nca_section_integrity_from_source(
            &header,
            info,
            0xC00 + 0x5000,
            &source,
            false,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, layout.block_count);
        assert_eq!(result.section_offset_bytes, layout.section_offset);
        assert_eq!(result.data_offset_bytes, layout.data_offset);
        assert_eq!(result.data_size_bytes, layout.data_size);
    }

    #[test]
    fn section_relative_verifier_rejects_mismatched_hash_and_short_source() {
        let (header, info, storage, layout) = valid_section_fixture();
        let section_start = layout.section_offset as usize;
        let section_end = section_start + 0x5000;
        let mut section = storage[section_start..section_end].to_vec();
        let local_data_offset = (layout.data_offset - layout.section_offset) as usize;
        section[local_data_offset] ^= 0x80;
        let source = SliceSource::new(&section);

        let mismatch = verify_nca_section_integrity_from_source(
            &header,
            info,
            0xC00 + 0x5000,
            &source,
            false,
        );
        assert_eq!(mismatch.error, ERROR_DATA_HASH_MISMATCH);
        assert_eq!(mismatch.mismatch_block_index, 0);

        let short_source = SliceSource::new(&section[..section.len() - 1]);
        let short = verify_nca_section_integrity_from_source(
            &header,
            info,
            0xC00 + 0x5000,
            &short_source,
            false,
        );
        assert_eq!(short.error, ERROR_SOURCE_READ_FAILURE);
    }

    fn atmosphere_reference_ctr_at_offset(
        bytes: &mut [u8],
        key: &[u8; 16],
        upper_iv: u64,
        absolute_nca_offset: u64,
    ) {
        use aes::{
            cipher::{Array, BlockCipherEncrypt, KeyInit},
            Aes128,
        };

        let key_array = Array::from(*key);
        let cipher = Aes128::new(&key_array);
        let mut counter = [0u8; 16];
        counter[..8].copy_from_slice(&upper_iv.to_be_bytes());
        counter[8..].copy_from_slice(&(absolute_nca_offset / 16).to_be_bytes());
        let mut stream_offset = (absolute_nca_offset % 16) as usize;
        let mut consumed = 0usize;
        while consumed < bytes.len() {
            let mut stream_block = Array::from(counter);
            cipher.encrypt_block(&mut stream_block);
            let count = core::cmp::min(16 - stream_offset, bytes.len() - consumed);
            for index in 0..count {
                bytes[consumed + index] ^= stream_block[stream_offset + index];
            }
            consumed += count;
            stream_offset = 0;
            // Atmosphère increments the entire 128-bit counter in big-endian order.
            for counter_index in (0..16).rev() {
                let (next, carry) = counter[counter_index].overflowing_add(1);
                counter[counter_index] = next;
                if !carry { break; }
            }
        }
    }

    #[test]
    fn matches_independent_openssl_aes_ctr_vector_at_absolute_nca_offset() {
        let key: [u8; 16] = core::array::from_fn(|index| index as u8);
        const UPPER_IV: u64 = 0x5566_7788_1122_3344;
        const ABSOLUTE_OFFSET: u64 = 0xC00;
        const PLAINTEXT: [u8; 64] = [
            0x0b,0x30,0x55,0x7a,0x9f,0xc4,0xe9,0x0e,
            0x33,0x58,0x7d,0xa2,0xc7,0xec,0x11,0x36,
            0x5b,0x80,0xa5,0xca,0xef,0x14,0x39,0x5e,
            0x83,0xa8,0xcd,0xf2,0x17,0x3c,0x61,0x86,
            0xab,0xd0,0xf5,0x1a,0x3f,0x64,0x89,0xae,
            0xd3,0xf8,0x1d,0x42,0x67,0x8c,0xb1,0xd6,
            0xfb,0x20,0x45,0x6a,0x8f,0xb4,0xd9,0xfe,
            0x23,0x48,0x6d,0x92,0xb7,0xdc,0x01,0x26,
        ];
        // Produced independently with OpenSSL EVP AES-128-CTR using IV
        // BE64(upper IV) || BE64(absolute NCA offset / 16).
        const CIPHERTEXT: [u8; 64] = [
            0xbc,0xf3,0x81,0xd0,0xa6,0x78,0x2b,0xf4,
            0x37,0x2b,0x46,0x82,0x80,0xbf,0x75,0x24,
            0x36,0xb4,0x14,0x63,0x3e,0x48,0x27,0x93,
            0x30,0xf7,0x83,0xb4,0x18,0x10,0xdd,0x94,
            0x3b,0x28,0xb7,0x4c,0x3f,0x9e,0x5d,0x67,
            0x17,0x8b,0xbb,0x3d,0xa9,0xec,0x9e,0x7e,
            0xbb,0xec,0xbe,0xcf,0x10,0x1d,0xb5,0xdd,
            0x57,0x82,0x64,0x83,0xb2,0xac,0x04,0xd3,
        ];

        let mut atmosphere_reference = CIPHERTEXT;
        atmosphere_reference_ctr_at_offset(
            &mut atmosphere_reference, &key, UPPER_IV, ABSOLUTE_OFFSET,
        );
        assert_eq!(atmosphere_reference, PLAINTEXT);

        let mut production = CIPHERTEXT;
        crate::nca_crypto::decrypt_aes_ctr_at_offset(
            &mut production, &key, UPPER_IV, ABSOLUTE_OFFSET,
        ).expect("valid reference vector");
        assert_eq!(production, atmosphere_reference);

        let mut partial_reference = CIPHERTEXT[7..31].to_vec();
        atmosphere_reference_ctr_at_offset(
            &mut partial_reference, &key, UPPER_IV, ABSOLUTE_OFFSET + 7,
        );
        assert_eq!(&partial_reference, &PLAINTEXT[7..31]);

        let mut partial_production = CIPHERTEXT[7..31].to_vec();
        crate::nca_crypto::decrypt_aes_ctr_at_offset(
            &mut partial_production, &key, UPPER_IV, ABSOLUTE_OFFSET + 7,
        ).expect("valid partial reference vector");
        assert_eq!(partial_production, partial_reference);
    }

    #[test]
    fn verifies_one_sector_metadata_section_layout_and_hash_regions() {
        let mut header = [0u8; FS_HEADER_SIZE];
        header[2] = 1;
        header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        header[4] = ENCRYPTION_NONE;
        header[0x28..0x2c].copy_from_slice(&0x200u32.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&EXPECTED_LAYER_COUNT.to_le_bytes());
        header[0x30..0x38].copy_from_slice(&0u64.to_le_bytes());
        header[0x38..0x40].copy_from_slice(&(HASH_SIZE as u64).to_le_bytes());
        header[0x40..0x48].copy_from_slice(&(HASH_SIZE as u64).to_le_bytes());
        header[0x48..0x50].copy_from_slice(&((0x200 - HASH_SIZE) as u64).to_le_bytes());

        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 7,
            hash_sectors: 1,
            reserved: 0xA1B2_C3D4,
        };
        let entry_size = 0xE00;
        let mut section = vec![0u8; 0x200];
        for (index, byte) in section[HASH_SIZE..].iter_mut().enumerate() {
            *byte = (index.wrapping_mul(37).wrapping_add(11) & 0xff) as u8;
        }
        let data_hash = crate::sha256::digest(&section[HASH_SIZE..]);
        section[..HASH_SIZE].copy_from_slice(&data_hash);
        let master_hash = crate::sha256::digest(&section[..HASH_SIZE]);
        header[0x08..0x28].copy_from_slice(&master_hash);

        let layout = parse_layout(&header, info, entry_size, false).unwrap();
        assert_eq!(layout.section_offset, 0xC00);
        assert_eq!(layout.hash_offset, 0xC00);
        assert_eq!(layout.hash_size, HASH_SIZE);
        assert_eq!(layout.data_offset, 0xC20);
        assert_eq!(layout.data_size, 0x1E0);

        let source = SliceSource::new(&section);
        let result = verify_nca_section_integrity_from_source(
            &header, info, entry_size, &source, false,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, 1);
        assert_eq!(result.section_offset_bytes, 0xC00);
        assert_eq!(result.hash_region_offset_bytes, 0xC00);
        assert_eq!(result.hash_region_size_bytes, HASH_SIZE as u64);
        assert_eq!(result.data_offset_bytes, 0xC20);
        assert_eq!(result.data_size_bytes, 0x1E0);
        assert_eq!(info.hash_sectors, 1);
        assert_eq!(info.reserved, 0xA1B2_C3D4);
    }

    fn make_ctr_test_key() -> crate::nca_crypto::SecretKey16 {
        const ENCRYPTED_BLOCK: [u8; 16] = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30,
            0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4, 0xc5, 0x5a,
        ];
        let access_key: [u8; 16] = core::array::from_fn(|index| index as u8);
        let mut key_area = [0u8; crate::nca_crypto::ENCRYPTED_KEY_AREA_SIZE];
        let offset = crate::nca_crypto::AES_CTR_KEY_OFFSET;
        key_area[offset..offset + ENCRYPTED_BLOCK.len()]
            .copy_from_slice(&ENCRYPTED_BLOCK);
        crate::nca_crypto::decrypt_aes_ctr_key(&key_area, &access_key).unwrap()
    }

    #[test]
    fn verifies_encrypted_nca_section_through_ctr_and_integrity_readers() {
        let (mut fs_header, info, storage, layout) = valid_section_fixture();
        fs_header[0..2].copy_from_slice(
            &crate::nca_ctr_reader::NCA_FS_HEADER_VERSION.to_le_bytes(),
        );
        fs_header[4] = crate::nca_ctr_reader::NCA_FS_ENCRYPTION_AES_CTR;

        let generation = 0x1122_3344u32;
        let secure_value = 0x5566_7788u32;
        fs_header[0x140..0x144].copy_from_slice(&generation.to_le_bytes());
        fs_header[0x144..0x148].copy_from_slice(&secure_value.to_le_bytes());
        let upper_iv = (u64::from(secure_value) << 32) | u64::from(generation);

        let key = make_ctr_test_key();
        let mut encrypted_nca = storage;
        let section_start = layout.section_offset as usize;
        let section_end = section_start + 0x5000;
        let mut reference_key = [0u8; 16];
        reference_key.copy_from_slice(key.as_bytes());
        atmosphere_reference_ctr_at_offset(
            &mut encrypted_nca[section_start..section_end],
            &reference_key,
            upper_iv,
            layout.section_offset,
        );

        let encrypted_source = SliceSource::new(&encrypted_nca);
        let mut main_header = crate::nca_main_header::NcaMainHeaderMetadataFfi::default();
        main_header.file_systems[0] = crate::nca_main_header::NcaFileSystemInfoFfi {
            start_sector: info.start_sector,
            end_sector: info.end_sector,
            hash_sectors: info.hash_sectors,
            reserved: info.reserved,
        };
        let decrypted_section = crate::nca_ctr_reader::NcaCtrSectionSource::from_file_system(
            &encrypted_source,
            &key,
            &main_header,
            &fs_header,
            0,
        ).unwrap();

        let result = verify_nca_section_integrity_from_source(
            &fs_header,
            info,
            (0xC00 + 0x5000) as u64,
            &decrypted_section,
            true,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, layout.block_count);
        assert_eq!(result.mismatch_block_index, NO_MISMATCH);
    }

    unsafe extern "C" fn read_memory_ffi(
        context: *mut c_void,
        offset: u64,
        destination: *mut u8,
        size: usize,
    ) -> u8 {
        if context.is_null() || (size != 0 && destination.is_null()) {
            return 0;
        }
        let bytes = unsafe { &*(context.cast::<Vec<u8>>()) };
        let Ok(start) = usize::try_from(offset) else {
            return 0;
        };
        let Some(end) = start.checked_add(size) else {
            return 0;
        };
        let Some(source) = bytes.get(start..end) else {
            return 0;
        };
        unsafe {
            core::ptr::copy_nonoverlapping(source.as_ptr(), destination, size);
        }
        1
    }

    #[test]
    fn legacy_ffi_entrypoint_forwards_to_shared_safe_verifier_core() {
        let (header, info, storage, layout) = valid_section_fixture();
        let context = (&storage as *const Vec<u8>).cast_mut().cast::<c_void>();
        let mut output = NcaSectionIntegrityResultFfi::default();

        let error = unsafe {
            peanuts_nca_section_integrity_verify(
                header.as_ptr(),
                header.len(),
                &info,
                0xC00 + 0x5000,
                Some(read_memory_ffi),
                context,
                0,
                &mut output,
            )
        };

        assert_eq!(error, ERROR_NONE);
        assert_eq!(output.error, ERROR_NONE);
        assert_eq!(output.blocks_verified, layout.block_count);
        assert_eq!(output.mismatch_block_index, NO_MISMATCH);
        assert_eq!(output.section_offset_bytes, layout.section_offset);
        assert_eq!(output.data_offset_bytes, layout.data_offset);
        assert_eq!(output.data_size_bytes, layout.data_size);
        assert_eq!(output.hash_region_offset_bytes, layout.hash_offset);
        assert_eq!(output.hash_region_size_bytes, layout.hash_size as u64);
        assert_eq!(output.expected_master_hash, header[0x08..0x28]);
        assert_eq!(output.calculated_master_hash, header[0x08..0x28]);
        assert_eq!(
            output.diagnostic_flags,
            DIAGNOSTIC_LAYOUT_AVAILABLE | DIAGNOSTIC_MASTER_HASHES_AVAILABLE,
        );
    }

    #[test]
    fn stable_ffi_layout() {
        assert!(abi_self_check());
        assert_eq!(core::mem::size_of::<NcaFileSystemInfoFfi>(), 16);
        assert_eq!(core::mem::size_of::<NcaSectionIntegrityResultFfi>(), 136);
    }
}
