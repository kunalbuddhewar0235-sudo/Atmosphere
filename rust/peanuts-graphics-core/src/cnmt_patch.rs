//! Bounded validator for CNMT PatchMetaExtendedData.
//!
//! This is a metadata-only structural validator. It does not interpret patch
//! install semantics, content identities, history keys, or delta payloads.

use core::{mem, ptr, slice};

pub const PATCH_DATA_OK: i32 = 0;
pub const PATCH_DATA_INVALID_INPUT: i32 = 1;
pub const PATCH_DATA_LAYOUT_OUT_OF_BOUNDS: i32 = 2;
pub const PATCH_DATA_AGGREGATE_COUNT_MISMATCH: i32 = 3;

pub const PATCH_DATA_HEADER_SIZE: usize = 0x1c;
pub const PATCH_HISTORY_HEADER_SIZE: usize = 0x38;
pub const PATCH_DELTA_HISTORY_SIZE: usize = 0x28;
pub const PATCH_DELTA_HEADER_SIZE: usize = 0x28;
pub const PATCH_FRAGMENT_SET_SIZE: usize = 0x34;
pub const PATCH_CONTENT_INFO_SIZE: usize = 0x18;
pub const PATCH_PACKAGED_CONTENT_INFO_SIZE: usize = 0x38;
pub const PATCH_FRAGMENT_INDICATOR_SIZE: usize = 0x04;
pub const CNMT_MAXIMUM_FILE_SIZE: usize = 16 * 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PatchExtendedDataSummaryFfi {
    pub history_count: u32,
    pub delta_history_count: u32,
    pub delta_count: u32,
    pub fragment_set_count: u32,
    pub history_content_count: u32,
    pub delta_content_count: u32,
    pub fragment_indicator_count: u32,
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

fn checked_add(lhs: usize, rhs: usize) -> Option<usize> {
    lhs.checked_add(rhs)
}

fn checked_table_end(
    current_offset: usize,
    count: u32,
    item_size: usize,
    total_size: usize,
) -> Option<usize> {
    let count = usize::try_from(count).ok()?;
    let table_bytes = count.checked_mul(item_size)?;
    let next_offset = checked_add(current_offset, table_bytes)?;
    (next_offset <= total_size).then_some(next_offset)
}

pub(crate) fn parse_patch_extended_data(bytes: &[u8]) -> Result<PatchExtendedDataSummaryFfi, i32> {
    if bytes.len() < PATCH_DATA_HEADER_SIZE || bytes.len() > CNMT_MAXIMUM_FILE_SIZE {
        return Err(PATCH_DATA_INVALID_INPUT);
    }

    let history_count = read_u32(bytes, 0x00);
    let delta_history_count = read_u32(bytes, 0x04);
    let delta_count = read_u32(bytes, 0x08);
    let fragment_set_count = read_u32(bytes, 0x0c);
    let history_content_count = read_u32(bytes, 0x10);
    let delta_content_count = read_u32(bytes, 0x14);

    let history_offset = PATCH_DATA_HEADER_SIZE;
    let delta_history_offset = checked_table_end(
        history_offset,
        history_count,
        PATCH_HISTORY_HEADER_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let delta_offset = checked_table_end(
        delta_history_offset,
        delta_history_count,
        PATCH_DELTA_HISTORY_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let fragment_set_offset = checked_table_end(
        delta_offset,
        delta_count,
        PATCH_DELTA_HEADER_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let history_content_offset = checked_table_end(
        fragment_set_offset,
        fragment_set_count,
        PATCH_FRAGMENT_SET_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let delta_content_offset = checked_table_end(
        history_content_offset,
        history_content_count,
        PATCH_CONTENT_INFO_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let tables_end = checked_table_end(
        delta_content_offset,
        delta_content_count,
        PATCH_PACKAGED_CONTENT_INFO_SIZE,
        bytes.len(),
    )
    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;

    let mut history_content_sum = 0u64;
    for index in 0..usize::try_from(history_count).map_err(|_| PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)? {
        let record_offset = history_offset
            .checked_add(
                index
                    .checked_mul(PATCH_HISTORY_HEADER_SIZE)
                    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?,
            )
            .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
        history_content_sum = history_content_sum
            .checked_add(u64::from(read_u16(bytes, record_offset + 0x30)))
            .ok_or(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)?;
        if history_content_sum > u64::from(u32::MAX) {
            return Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH);
        }
    }

    let mut delta_content_sum = 0u64;
    let mut delta_fragment_set_sum = 0u64;
    for index in 0..usize::try_from(delta_count).map_err(|_| PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)? {
        let record_offset = delta_offset
            .checked_add(
                index
                    .checked_mul(PATCH_DELTA_HEADER_SIZE)
                    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?,
            )
            .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
        delta_fragment_set_sum = delta_fragment_set_sum
            .checked_add(u64::from(read_u16(bytes, record_offset + 0x18)))
            .ok_or(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)?;
        delta_content_sum = delta_content_sum
            .checked_add(u64::from(read_u16(bytes, record_offset + 0x20)))
            .ok_or(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)?;
        if delta_fragment_set_sum > u64::from(u32::MAX)
            || delta_content_sum > u64::from(u32::MAX)
        {
            return Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH);
        }
    }

    if history_content_sum != u64::from(history_content_count)
        || delta_content_sum != u64::from(delta_content_count)
        || delta_fragment_set_sum != u64::from(fragment_set_count)
    {
        return Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH);
    }

    let mut fragment_indicator_count = 0u64;
    for index in 0..usize::try_from(fragment_set_count)
        .map_err(|_| PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?
    {
        let record_offset = fragment_set_offset
            .checked_add(
                index
                    .checked_mul(PATCH_FRAGMENT_SET_SIZE)
                    .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?,
            )
            .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
        fragment_indicator_count = fragment_indicator_count
            .checked_add(u64::from(read_u16(bytes, record_offset + 0x2c)))
            .ok_or(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)?;
        if fragment_indicator_count > u64::from(u32::MAX) {
            return Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH);
        }
    }

    let indicator_bytes = usize::try_from(fragment_indicator_count)
        .map_err(|_| PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?
        .checked_mul(PATCH_FRAGMENT_INDICATOR_SIZE)
        .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    let expected_size = checked_add(tables_end, indicator_bytes)
        .ok_or(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)?;
    if expected_size != bytes.len() {
        return Err(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS);
    }

    Ok(PatchExtendedDataSummaryFfi {
        history_count,
        delta_history_count,
        delta_count,
        fragment_set_count,
        history_content_count,
        delta_content_count,
        fragment_indicator_count: fragment_indicator_count as u32,
    })
}

/// Validates one bounded PatchMetaExtendedData span.
///
/// # Safety
/// When non-null, `bytes` must refer to `size` readable bytes and `output`
/// must point to one aligned writable summary. The output is cleared before
/// validation and no caller pointer is retained.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_patch_extended_data_validate(
    bytes: *const u8,
    size: usize,
    output: *mut PatchExtendedDataSummaryFfi,
) -> i32 {
    if output.is_null() {
        return PATCH_DATA_INVALID_INPUT;
    }
    unsafe { ptr::write(output, PatchExtendedDataSummaryFfi::default()) };

    if bytes.is_null() || size > CNMT_MAXIMUM_FILE_SIZE {
        return PATCH_DATA_INVALID_INPUT;
    }
    // SAFETY: the caller provides a readable span when bytes is non-null.
    let input = unsafe { slice::from_raw_parts(bytes, size) };
    match parse_patch_extended_data(input) {
        Ok(summary) => {
            unsafe { ptr::write(output, summary) };
            PATCH_DATA_OK
        }
        Err(error) => error,
    }
}

pub fn abi_self_check() -> bool {
    mem::size_of::<PatchExtendedDataSummaryFfi>() == 28
}

const _: () = {
    assert!(mem::size_of::<PatchExtendedDataSummaryFfi>() == 28);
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

    fn empty_fixture() -> Vec<u8> {
        vec![0; PATCH_DATA_HEADER_SIZE]
    }

    fn complete_fixture() -> Vec<u8> {
        let history = PATCH_DATA_HEADER_SIZE;
        let delta_history = history + PATCH_HISTORY_HEADER_SIZE;
        let delta = delta_history + PATCH_DELTA_HISTORY_SIZE;
        let fragment = delta + PATCH_DELTA_HEADER_SIZE;
        let history_content = fragment + PATCH_FRAGMENT_SET_SIZE;
        let delta_content = history_content + PATCH_CONTENT_INFO_SIZE;
        let indicators = delta_content + PATCH_PACKAGED_CONTENT_INFO_SIZE;
        let mut bytes = vec![0; indicators + 2 * PATCH_FRAGMENT_INDICATOR_SIZE];

        put_u32(&mut bytes, 0x00, 1);
        put_u32(&mut bytes, 0x04, 1);
        put_u32(&mut bytes, 0x08, 1);
        put_u32(&mut bytes, 0x0c, 1);
        put_u32(&mut bytes, 0x10, 1);
        put_u32(&mut bytes, 0x14, 1);

        put_u16(&mut bytes, history + 0x30, 1);
        put_u16(&mut bytes, delta + 0x18, 1);
        put_u16(&mut bytes, delta + 0x20, 1);
        put_u16(&mut bytes, fragment + 0x2c, 2);
        bytes
    }

    #[test]
    fn accepts_empty_patch_tables() {
        let bytes = empty_fixture();
        let result = parse_patch_extended_data(&bytes).unwrap();
        assert_eq!(result, PatchExtendedDataSummaryFfi::default());
    }

    #[test]
    fn validates_all_table_extents_and_aggregates() {
        let bytes = complete_fixture();
        let result = parse_patch_extended_data(&bytes).unwrap();
        assert_eq!(result.history_count, 1);
        assert_eq!(result.delta_history_count, 1);
        assert_eq!(result.delta_count, 1);
        assert_eq!(result.fragment_set_count, 1);
        assert_eq!(result.history_content_count, 1);
        assert_eq!(result.delta_content_count, 1);
        assert_eq!(result.fragment_indicator_count, 2);
    }

    #[test]
    fn rejects_aggregate_count_mismatches() {
        let mut bytes = complete_fixture();
        put_u16(&mut bytes, PATCH_DATA_HEADER_SIZE + 0x30, 2);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)
        );

        let mut bytes = complete_fixture();
        let delta = PATCH_DATA_HEADER_SIZE
            + PATCH_HISTORY_HEADER_SIZE
            + PATCH_DELTA_HISTORY_SIZE;
        put_u16(&mut bytes, delta + 0x18, 0);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)
        );

        let mut bytes = complete_fixture();
        put_u16(&mut bytes, delta + 0x20, 0);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_AGGREGATE_COUNT_MISMATCH)
        );
    }

    #[test]
    fn rejects_truncated_tables_and_inconsistent_fragment_counts() {
        let mut bytes = complete_fixture();
        bytes.pop();
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)
        );

        let mut bytes = complete_fixture();
        let fragment = PATCH_DATA_HEADER_SIZE
            + PATCH_HISTORY_HEADER_SIZE
            + PATCH_DELTA_HISTORY_SIZE
            + PATCH_DELTA_HEADER_SIZE;
        put_u16(&mut bytes, fragment + 0x2c, 3);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)
        );
    }

    #[test]
    fn rejects_unaccounted_trailing_bytes() {
        let mut bytes = empty_fixture();
        bytes.push(0);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)
        );
    }

    #[test]
    fn rejects_invalid_inputs_and_oversized_spans() {
        assert_eq!(
            parse_patch_extended_data(&[]),
            Err(PATCH_DATA_INVALID_INPUT)
        );
        let huge = vec![0; CNMT_MAXIMUM_FILE_SIZE + 1];
        assert_eq!(
            parse_patch_extended_data(&huge),
            Err(PATCH_DATA_INVALID_INPUT)
        );
        let mut bytes = empty_fixture();
        put_u32(&mut bytes, 0, u32::MAX);
        assert_eq!(
            parse_patch_extended_data(&bytes),
            Err(PATCH_DATA_LAYOUT_OUT_OF_BOUNDS)
        );
    }

    #[test]
    fn c_abi_clears_output_on_failure_and_returns_summary() {
        let bytes = complete_fixture();
        let mut output = PatchExtendedDataSummaryFfi::default();
        let status = unsafe {
            peanuts_cnmt_patch_extended_data_validate(
                bytes.as_ptr(),
                bytes.len(),
                &mut output,
            )
        };
        assert_eq!(status, PATCH_DATA_OK);
        assert_eq!(output.history_count, 1);
        assert_eq!(output.fragment_indicator_count, 2);

        let invalid = [0u8; 1];
        output.history_count = 99;
        let status = unsafe {
            peanuts_cnmt_patch_extended_data_validate(
                invalid.as_ptr(),
                invalid.len(),
                &mut output,
            )
        };
        assert_eq!(status, PATCH_DATA_INVALID_INPUT);
        assert_eq!(output, PatchExtendedDataSummaryFfi::default());
    }
}
