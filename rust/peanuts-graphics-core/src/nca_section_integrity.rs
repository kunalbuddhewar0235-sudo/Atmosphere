//! Rust-owned verifier for NCA HierarchicalSha256Hash sections.
//! Storage reads use a narrow host callback; SHA-256 is computed in Rust.
use core::{ffi::c_void, mem, ptr};
use crate::guest_memory_pools::GuestMemoryPools;

const FS_HEADER_SIZE: usize = 0x200;
const HASH_SIZE: usize = 0x20;
const SECTOR_SIZE: u64 = 0x200;
const MINIMUM_SECTION_START_SECTOR: u64 = 0xC00 / SECTOR_SIZE;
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
const ERROR_HASH_REGION_TOO_SMALL: i32 = 16;
const ERROR_ALLOCATION_FAILURE: i32 = 17;
const ERROR_SOURCE_READ_FAILURE: i32 = 18;
const ERROR_SYSTEM_MEMORY_BUDGET_EXCEEDED: i32 = 21;
const ERROR_MASTER_HASH_MISMATCH: i32 = 19;
const ERROR_DATA_HASH_MISMATCH: i32 = 20;
const NO_MISMATCH: u64 = u64::MAX;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct NcaFileSystemInfoFfi {
    pub start_sector: u32,
    pub end_sector: u32,
    pub hash_sectors: u32,
    pub reserved: u32,
}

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
        }
    }
}

type ReadAtFn = unsafe fn(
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
    hash_size: u64,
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
    if start_sector < MINIMUM_SECTION_START_SECTOR || end_sector <= start_sector {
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
    // Atmosphère validates the native field as a nonzero power of two.
    // Do not impose a smaller emulator-only cap; data is hashed in bounded
    // windows below, even when a retail block exceeds the window size.
    if block_size_u32 == 0 || !block_size_u32.is_power_of_two() {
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
    let hash_size = hash_region.size;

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
    memory_pools: Option<&GuestMemoryPools>,
) -> NcaSectionIntegrityResultFfi
where
    F: FnMut(u64, &mut [u8]) -> bool,
{
    let layout = match parse_layout(header, fs_info, nca_entry_size, aes_ctr_plaintext_reads) {
        Ok(value) => value,
        Err(error) => return failure(error, 0, NO_MISMATCH),
    };

    // Atmosphere's HierarchicalSha256Storage accepts a hash region containing
    // one digest per data block; the region is not limited to one hash block.
    // Stream its master-hash pass and then verify data in bounded hash windows,
    // so large retail NCAs do not require materializing their entire hash tree.
    const HASH_WINDOW_BYTES: usize = 64 * 1024;
    const DATA_WINDOW_BYTES: usize = 64 * 1024;
    let hash_window_capacity = match usize::try_from(
        layout.hash_size.min(HASH_WINDOW_BYTES as u64)
    ) {
        Ok(value) if value >= HASH_SIZE => value,
        _ => return failure(ERROR_INVALID_REGION, 0, NO_MISMATCH),
    };
    let scratch_bytes = match hash_window_capacity
        .checked_add(DATA_WINDOW_BYTES)
        .and_then(|bytes| bytes.checked_add(2 * 64))
        .and_then(|bytes| u64::try_from(bytes).ok())
    {
        Some(bytes) => bytes,
        None => return failure(ERROR_SYSTEM_MEMORY_BUDGET_EXCEEDED, 0, NO_MISMATCH),
    };
    let _scratch_reservation = match memory_pools {
        Some(pools) => match pools.reserve_system_temporary(scratch_bytes.max(1)) {
            Ok(reservation) => Some(reservation),
            Err(_) => return failure(ERROR_SYSTEM_MEMORY_BUDGET_EXCEEDED, 0, NO_MISMATCH),
        },
        None => None,
    };

    let mut hash_window = Vec::new();
    if hash_window.try_reserve_exact(hash_window_capacity).is_err() {
        return failure(ERROR_ALLOCATION_FAILURE, 0, NO_MISMATCH);
    }
    hash_window.resize(hash_window_capacity, 0);

    let mut data_window = Vec::new();
    if data_window.try_reserve_exact(DATA_WINDOW_BYTES).is_err() {
        return failure(ERROR_ALLOCATION_FAILURE, 0, NO_MISMATCH);
    }
    data_window.resize(DATA_WINDOW_BYTES, 0);

    // First authenticate the complete hash region against the FS-header
    // master hash. Do not trust any per-block digest before this succeeds.
    let mut hasher = crate::sha256::Sha256::new();
    let mut hash_region_consumed = 0u64;
    while hash_region_consumed < layout.hash_size {
        let remaining = layout.hash_size - hash_region_consumed;
        let current_size = core::cmp::min(remaining, hash_window_capacity as u64) as usize;
        let absolute_offset = match layout.hash_offset.checked_add(hash_region_consumed) {
            Some(value) => value,
            None => return failure(ERROR_INVALID_REGION, 0, NO_MISMATCH),
        };
        if !read_exact(absolute_offset, &mut hash_window[..current_size]) {
            return failure(ERROR_SOURCE_READ_FAILURE, 0, NO_MISMATCH);
        }
        hasher.update(&hash_window[..current_size]);
        hash_region_consumed += current_size as u64;
    }

    let master_hash = hasher.finalize();
    if !constant_time_equal(&master_hash, &header[0x08..0x28]) {
        return failure(ERROR_MASTER_HASH_MISMATCH, 0, NO_MISMATCH);
    }

    // After the master hash authenticates the hash table, read bounded digest
    // windows and compare each one with its corresponding data block.
    let digests_per_window = (hash_window_capacity / HASH_SIZE) as u64;
    if digests_per_window == 0 {
        return failure(ERROR_INVALID_REGION, 0, NO_MISMATCH);
    }
    let mut blocks_verified = 0u64;
    while blocks_verified < layout.block_count {
        let current_block_count = core::cmp::min(
            layout.block_count - blocks_verified,
            digests_per_window,
        );
        let current_hash_bytes = match usize::try_from(current_block_count)
            .ok()
            .and_then(|count| count.checked_mul(HASH_SIZE))
        {
            Some(value) => value,
            None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
        };
        let hash_byte_offset = match blocks_verified
            .checked_mul(HASH_SIZE as u64)
            .and_then(|offset| layout.hash_offset.checked_add(offset))
        {
            Some(value) => value,
            None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
        };
        if !read_exact(hash_byte_offset, &mut hash_window[..current_hash_bytes]) {
            return failure(ERROR_SOURCE_READ_FAILURE, blocks_verified, NO_MISMATCH);
        }

        let window_first_block = blocks_verified;
        for window_index in 0..current_block_count {
            // Keep the batch base stable while blocks_verified advances after
            // each successful comparison in this window.
            let block_index = match window_first_block.checked_add(window_index) {
                Some(value) => value,
                None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
            };
            let block_offset = match block_index.checked_mul(layout.block_size as u64) {
                Some(value) => value,
                None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
            };
            let absolute_block_offset = match layout.data_offset.checked_add(block_offset) {
                Some(value) => value,
                None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
            };
            let remaining = layout.data_size - block_offset;
            let current_size = core::cmp::min(remaining, layout.block_size as u64);
            let mut data_hasher = crate::sha256::Sha256::new();
            let mut block_consumed = 0u64;
            while block_consumed < current_size {
                let chunk_size = core::cmp::min(
                    current_size - block_consumed,
                    data_window.len() as u64,
                ) as usize;
                let chunk_offset = match absolute_block_offset.checked_add(block_consumed) {
                    Some(value) => value,
                    None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
                };
                if !read_exact(chunk_offset, &mut data_window[..chunk_size]) {
                    return failure(ERROR_SOURCE_READ_FAILURE, blocks_verified, NO_MISMATCH);
                }
                data_hasher.update(&data_window[..chunk_size]);
                block_consumed += chunk_size as u64;
            }

            let calculated_hash = data_hasher.finalize();
            let expected_offset = match usize::try_from(window_index)
                .ok()
                .and_then(|index| index.checked_mul(HASH_SIZE))
            {
                Some(value) => value,
                None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
            };
            let expected_end = match expected_offset.checked_add(HASH_SIZE) {
                Some(value) => value,
                None => return failure(ERROR_INVALID_REGION, blocks_verified, NO_MISMATCH),
            };
            if expected_end > current_hash_bytes
                || !constant_time_equal(
                    &calculated_hash,
                    &hash_window[expected_offset..expected_end],
                )
            {
                return failure(ERROR_DATA_HASH_MISMATCH, blocks_verified, block_index);
            }
            blocks_verified += 1;
        }
    }

    NcaSectionIntegrityResultFfi {
        error: ERROR_NONE,
        reserved: 0,
        blocks_verified,
        mismatch_block_index: NO_MISMATCH,
        section_offset_bytes: layout.section_offset,
        data_offset_bytes: layout.data_offset,
        data_size_bytes: layout.data_size,
    }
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
    verify_nca_section_integrity_from_source_with_memory_pools(
        fs_header,
        fs_info,
        nca_entry_size,
        plaintext_section,
        aes_ctr_plaintext_reads,
        None,
    )
}

/// Pool-aware variant used by the production title loader. The reserved
/// System-core scratch budget covers both hash-tree and block-read buffers.
pub fn verify_nca_section_integrity_from_source_with_memory_pools(
    fs_header: &[u8],
    fs_info: NcaFileSystemInfoFfi,
    nca_entry_size: u64,
    plaintext_section: &dyn crate::package::ReadAt,
    aes_ctr_plaintext_reads: bool,
    memory_pools: Option<&GuestMemoryPools>,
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
        memory_pools,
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
pub unsafe fn peanuts_nca_section_integrity_verify(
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

    let Some(callback) = read_at else {
        let result = failure(ERROR_INVALID_INPUT, 0, NO_MISMATCH);
        unsafe { ptr::write(output, result) };
        return result.error;
    };
    if fs_header.is_null() || fs_info.is_null() {
        let result = failure(ERROR_INVALID_INPUT, 0, NO_MISMATCH);
        unsafe { ptr::write(output, result) };
        return result.error;
    }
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
        None,
    );
    unsafe { ptr::write(output, result) };
    result.error
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && mem::size_of::<NcaFileSystemInfoFfi>() == 16
        && mem::size_of::<NcaSectionIntegrityResultFfi>() == 48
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
    fn verifies_hash_region_larger_than_hash_block_with_bounded_reads() {
        let mut header = [0u8; FS_HEADER_SIZE];
        header[2] = 1;
        header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        header[4] = ENCRYPTION_NONE;
        header[0x28..0x2c].copy_from_slice(&32u32.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&EXPECTED_LAYER_COUNT.to_le_bytes());
        header[0x30..0x38].copy_from_slice(&0u64.to_le_bytes());
        header[0x38..0x40].copy_from_slice(&64u64.to_le_bytes());
        header[0x40..0x48].copy_from_slice(&64u64.to_le_bytes());
        header[0x48..0x50].copy_from_slice(&64u64.to_le_bytes());

        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 7,
            hash_sectors: 0,
            reserved: 0,
        };
        let mut section = vec![0u8; 0x200];
        section[64..96].fill(0x11);
        section[96..128].fill(0x22);
        let first_hash = crate::sha256::digest(&section[64..96]);
        let second_hash = crate::sha256::digest(&section[96..128]);
        section[..HASH_SIZE].copy_from_slice(&first_hash);
        section[HASH_SIZE..HASH_SIZE * 2].copy_from_slice(&second_hash);
        let master_hash = crate::sha256::digest(&section[..64]);
        header[0x08..0x28].copy_from_slice(&master_hash);

        let source = SliceSource::new(&section);
        let result = verify_nca_section_integrity_from_source(
            &header,
            info,
            0xE00,
            &source,
            false,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, 2);
    }

    #[test]
    fn verifies_hash_and_data_regions_across_the_64k_window_boundary() {
        const BLOCK_COUNT: usize = (64 * 1024 / HASH_SIZE) + 1;
        const DATA_SIZE: usize = BLOCK_COUNT * 32;
        const HASH_OFFSET: usize = 0;
        const HASH_SIZE_BYTES: usize = BLOCK_COUNT * HASH_SIZE;
        const DATA_OFFSET: usize = (HASH_SIZE_BYTES + 0x1ff) & !0x1ff;
        const SECTION_SIZE: usize = DATA_OFFSET + DATA_SIZE;
        let section_sectors = SECTION_SIZE.div_ceil(SECTOR_SIZE as usize);

        let mut header = [0u8; FS_HEADER_SIZE];
        header[2] = 1;
        header[3] = HASH_TYPE_HIERARCHICAL_SHA256;
        header[4] = ENCRYPTION_NONE;
        header[0x28..0x2c].copy_from_slice(&32u32.to_le_bytes());
        header[0x2c..0x30].copy_from_slice(&EXPECTED_LAYER_COUNT.to_le_bytes());
        header[0x30..0x38].copy_from_slice(&(HASH_OFFSET as u64).to_le_bytes());
        header[0x38..0x40].copy_from_slice(&(HASH_SIZE_BYTES as u64).to_le_bytes());
        header[0x40..0x48].copy_from_slice(&(DATA_OFFSET as u64).to_le_bytes());
        header[0x48..0x50].copy_from_slice(&(DATA_SIZE as u64).to_le_bytes());

        let mut section = vec![0u8; section_sectors * SECTOR_SIZE as usize];
        let mut hash_table = vec![0u8; HASH_SIZE_BYTES];
        for block_index in 0..BLOCK_COUNT {
            let block_start = DATA_OFFSET + block_index * 32;
            for (byte_index, byte) in section[block_start..block_start + 32].iter_mut().enumerate() {
                *byte = (block_index as u8)
                    .wrapping_mul(37)
                    .wrapping_add((byte_index as u8).wrapping_mul(13));
            }
            let digest = crate::sha256::digest(&section[block_start..block_start + 32]);
            let digest_start = block_index * HASH_SIZE;
            hash_table[digest_start..digest_start + HASH_SIZE].copy_from_slice(&digest);
        }
        section[HASH_OFFSET..HASH_OFFSET + HASH_SIZE_BYTES].copy_from_slice(&hash_table);
        header[0x08..0x28].copy_from_slice(&crate::sha256::digest(&hash_table));

        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 6 + section_sectors as u32,
            hash_sectors: 0,
            reserved: 0,
        };
        let source = SliceSource::new(&section);
        let nca_entry_size = 6 * SECTOR_SIZE + section.len() as u64;
        let result = verify_nca_section_integrity_from_source(
            &header,
            info,
            nca_entry_size,
            &source,
            false,
        );

        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, BLOCK_COUNT as u64);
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
        let header_overlap = NcaFileSystemInfoFfi { start_sector: 5, end_sector: 46, hash_sectors: 0, reserved: 0 };
        assert_eq!(parse_layout(&header, header_overlap, 0x10000, false), Err(ERROR_INVALID_SECTION_RANGE));
        let info = NcaFileSystemInfoFfi { start_sector: 6, end_sector: 46, hash_sectors: 0, reserved: 0 };
        assert_eq!(parse_layout(&header, info, 0x1000, false), Err(ERROR_SECTION_OUT_OF_BOUNDS));
        header[0x40..0x48].copy_from_slice(&0x208u64.to_le_bytes());
        assert_eq!(parse_layout(&header, info, 0x10000, false), Err(ERROR_REGIONS_OVERLAP));
    }

    #[test]
    fn accepts_switch_power_of_two_hash_blocks_above_one_mib_with_bounded_scratch() {
        let mut header = valid_header();
        let block_size = 2 * 1024 * 1024usize;
        header[0x28..0x2c].copy_from_slice(&(block_size as u32).to_le_bytes());
        let data_size = block_size as u64 + 1;
        header[0x48..0x50].copy_from_slice(&data_size.to_le_bytes());
        let section_size = 0x202000u64;
        let info = NcaFileSystemInfoFfi {
            start_sector: 6,
            end_sector: 6 + (section_size / SECTOR_SIZE) as u32,
            hash_sectors: 0,
            reserved: 0,
        };
        let entry_size = 0xC00 + section_size;
        let layout = parse_layout(&header, info, entry_size, false).unwrap();
        assert_eq!(layout.block_count, 2);

        let mut storage = vec![0u8; entry_size as usize];
        let data_start = layout.data_offset as usize;
        for (index, byte) in storage[data_start..data_start + data_size as usize]
            .iter_mut()
            .enumerate()
        {
            *byte = (index.wrapping_mul(19).wrapping_add(7) & 0xff) as u8;
        }
        let hash_start = layout.hash_offset as usize;
        for block_index in 0..layout.block_count {
            let block_offset = block_index as usize * block_size;
            let current_size = core::cmp::min(
                data_size - block_offset as u64,
                block_size as u64,
            ) as usize;
            let digest = crate::sha256::digest(
                &storage[data_start + block_offset..data_start + block_offset + current_size],
            );
            let digest_start = hash_start + block_index as usize * HASH_SIZE;
            storage[digest_start..digest_start + HASH_SIZE].copy_from_slice(&digest);
        }
        let master_hash = crate::sha256::digest(
            &storage[hash_start..hash_start + layout.hash_size as usize],
        );
        header[0x08..0x28].copy_from_slice(&master_hash);

        let result = verify_inner_with_reader(
            &header,
            info,
            entry_size,
            |offset, destination| read_memory(&storage, offset, destination),
            false,
            None,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, 2);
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
            &storage[hash_start..hash_start + layout.hash_size as usize],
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
            None,
        );
        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, layout.block_count);
        assert_eq!(result.mismatch_block_index, NO_MISMATCH);
        assert_eq!(result.section_offset_bytes, layout.section_offset);
        assert_eq!(result.data_offset_bytes, layout.data_offset);
        assert_eq!(result.data_size_bytes, layout.data_size);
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
            None,
        );
        assert_eq!(master_failure.error, ERROR_MASTER_HASH_MISMATCH);
        assert_eq!(master_failure.blocks_verified, 0);

        let (header, info, mut storage, layout) = valid_section_fixture();
        storage[layout.data_offset as usize] ^= 0x80;
        let data_failure = verify_inner_with_reader(
            &header,
            info,
            0xC00 + 0x5000,
            |offset, destination| read_memory(&storage, offset, destination),
            false,
            None,
        );
        assert_eq!(data_failure.error, ERROR_DATA_HASH_MISMATCH);
        assert_eq!(data_failure.mismatch_block_index, 0);
        assert_eq!(data_failure.blocks_verified, 0);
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
        crate::nca_crypto::decrypt_aes_ctr_at_offset(
            &mut encrypted_nca[section_start..section_end],
            key.as_bytes(),
            upper_iv,
            layout.section_offset,
        ).unwrap();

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

    unsafe fn read_memory_ffi(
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
    }

    #[test]
    fn stable_ffi_layout() {
        assert!(abi_self_check());
        assert_eq!(core::mem::size_of::<NcaSectionIntegrityResultFfi>(), 48);
    }

    #[test]
    fn pooled_nca_integrity_reserves_and_releases_system_scratch() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        };

        let (header, info, storage, layout) = valid_section_fixture();
        let section_start = layout.section_offset as usize;
        let section_end = section_start + 0x5000;
        let source = SliceSource::new(&storage[section_start..section_end]);
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();

        let result = verify_nca_section_integrity_from_source_with_memory_pools(
            &header,
            info,
            0xC00 + 0x5000,
            &source,
            false,
            Some(&pools),
        );

        assert_eq!(result.error, ERROR_NONE);
        assert_eq!(result.blocks_verified, layout.block_count);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn nca_integrity_fails_closed_when_system_scratch_budget_is_exhausted() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, SYSTEM_CORE_DISCIPLINE_BYTES,
        };

        let (header, info, storage, layout) = valid_section_fixture();
        let section_start = layout.section_offset as usize;
        let section_end = section_start + 0x5000;
        let source = SliceSource::new(&storage[section_start..section_end]);
        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let scratch_bytes = (core::cmp::min(layout.hash_size, 64 * 1024) as usize
            + layout.block_size + 128) as u64;
        let filler_bytes = SYSTEM_CORE_DISCIPLINE_BYTES - scratch_bytes + 1;
        let filler = pools.reserve_system_core(filler_bytes).unwrap();

        let result = verify_nca_section_integrity_from_source_with_memory_pools(
            &header,
            info,
            0xC00 + 0x5000,
            &source,
            false,
            Some(&pools),
        );

        assert_eq!(result.error, ERROR_SYSTEM_MEMORY_BUDGET_EXCEEDED);
        assert_eq!(result.blocks_verified, 0);
        assert_eq!(pools.snapshot().system_core_used_bytes, filler_bytes);

        drop(filler);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

}
