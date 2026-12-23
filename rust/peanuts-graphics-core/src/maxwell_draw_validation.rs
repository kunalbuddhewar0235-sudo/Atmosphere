//! Rust-owned Maxwell B197 draw-trigger validation and index-range arithmetic.
//!
//! This module intentionally contains only deterministic validation. C++ keeps
//! ownership of public draw objects, immutable snapshots and shared lifetimes.

pub const DRAW_VALIDATION_OK: i32 = 0;
pub const DRAW_VALIDATION_INVALID_POINTER: i32 = -1;
pub const DRAW_VALIDATION_ZERO_ARRAY_COUNT: i32 = 1;
pub const DRAW_VALIDATION_ZERO_INDEXED_COUNT: i32 = 2;
pub const DRAW_VALIDATION_MISSING_VERTEX_BEGIN: i32 = 3;
pub const DRAW_VALIDATION_MISSING_ARRAY_FIRST: i32 = 4;
pub const DRAW_VALIDATION_MISSING_ELEMENTS_FIRST: i32 = 5;
pub const DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER: i32 = 6;
pub const DRAW_VALIDATION_INVALID_INDEX_ELEMENT_SIZE: i32 = 7;
pub const DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW: i32 = 8;
pub const DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT: i32 = 9;
pub const DRAW_VALIDATION_DRAW_EVENT_LIMIT_EXCEEDED: i32 = 10;

/// Flat synchronous input. Boolean-like values are u8 to keep the C ABI explicit.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellDrawValidationInput {
    pub indexed: u8,
    pub first_valid: u8,
    pub vertex_begin_valid: u8,
    pub index_address_valid: u8,
    pub index_limit_valid: u8,
    pub index_size_valid: u8,
    /// Maxwell index enum: 0 = U8, 1 = U16, 2 = U32.
    pub index_element_size: u8,
    pub reserved: u8,
    pub first: u32,
    pub count: u32,
    pub vertex_begin_value: u32,
    pub draw_count: u32,
    pub max_draw_count: u32,
    pub index_address: u64,
    pub index_limit_address: u64,
}

/// Derived scalar values consumed by the C++ draw/snapshot facade.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaxwellDrawValidationResult {
    pub topology: u32,
    pub instance_subsequent: u32,
    pub index_element_bytes: u32,
    pub reserved: u32,
    pub index_start_address: u64,
    pub index_end_address: u64,
}

pub(crate) fn validate_guest_draw(
    input: &MaxwellDrawValidationInput,
) -> Result<MaxwellDrawValidationResult, i32> {
    let mut output = MaxwellDrawValidationResult::default();
    let status = validate(input, &mut output);
    if status == DRAW_VALIDATION_OK {
        Ok(output)
    } else {
        Err(status)
    }
}

fn validate(input: &MaxwellDrawValidationInput, output: &mut MaxwellDrawValidationResult) -> i32 {
    let indexed = input.indexed != 0;
    if input.count == 0 {
        return if indexed { DRAW_VALIDATION_ZERO_INDEXED_COUNT } else { DRAW_VALIDATION_ZERO_ARRAY_COUNT };
    }
    if input.vertex_begin_valid == 0 { return DRAW_VALIDATION_MISSING_VERTEX_BEGIN; }
    if input.first_valid == 0 {
        return if indexed { DRAW_VALIDATION_MISSING_ELEMENTS_FIRST } else { DRAW_VALIDATION_MISSING_ARRAY_FIRST };
    }

    let mut derived = MaxwellDrawValidationResult {
        topology: input.vertex_begin_value & 0xffff,
        instance_subsequent: (input.vertex_begin_value >> 26) & 1,
        ..MaxwellDrawValidationResult::default()
    };

    if indexed {
        if input.index_address_valid == 0 || input.index_limit_valid == 0 || input.index_size_valid == 0 {
            return DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER;
        }
        let element_bytes = match input.index_element_size {
            0 => 1u64, 1 => 2u64, 2 => 4u64,
            _ => return DRAW_VALIDATION_INVALID_INDEX_ELEMENT_SIZE,
        };
        let first_byte = match u64::from(input.first).checked_mul(element_bytes) {
            Some(value) => value, None => return DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW,
        };
        let read_bytes = match u64::from(input.count).checked_mul(element_bytes) {
            Some(value) => value, None => return DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW,
        };
        let start = match input.index_address.checked_add(first_byte) {
            Some(value) => value, None => return DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW,
        };
        let end = match start.checked_add(read_bytes) {
            Some(value) => value, None => return DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW,
        };

        // Preserve the established conservative strict end boundary. Whether
        // LIMIT_ADDRESS is inclusive has not yet been established.
        if start < input.index_address || end >= input.index_limit_address {
            return DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT;
        }
        derived.index_element_bytes = element_bytes as u32;
        derived.index_start_address = start;
        derived.index_end_address = end;
    }

    // Keep the same ordering as the old C++ path: range validation precedes
    // the draw-event capacity check.
    if input.draw_count >= input.max_draw_count { return DRAW_VALIDATION_DRAW_EVENT_LIMIT_EXCEEDED; }
    *output = derived;
    DRAW_VALIDATION_OK
}

/// # Safety
/// input and output must be non-null, aligned and valid for one respective ABI
/// record. The function retains neither pointer after returning.
#[no_mangle]
pub unsafe extern "C" fn peanuts_maxwell_b_validate_draw(
    input: *const MaxwellDrawValidationInput,
    output: *mut MaxwellDrawValidationResult,
) -> i32 {
    if input.is_null() || output.is_null() { return DRAW_VALIDATION_INVALID_POINTER; }
    let input = unsafe { &*input };
    let output = unsafe { &mut *output };
    validate(input, output)
}

pub fn abi_self_check() -> bool {
    core::mem::size_of::<MaxwellDrawValidationInput>() == 48
        && core::mem::offset_of!(MaxwellDrawValidationInput, first) == 8
        && core::mem::offset_of!(MaxwellDrawValidationInput, index_address) == 32
        && core::mem::size_of::<MaxwellDrawValidationResult>() == 32
        && core::mem::offset_of!(MaxwellDrawValidationResult, index_start_address) == 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> MaxwellDrawValidationInput {
        MaxwellDrawValidationInput {
            first_valid: 1, vertex_begin_valid: 1, first: 2, count: 6,
            vertex_begin_value: (1 << 26) | 4, max_draw_count: 256,
            ..MaxwellDrawValidationInput::default()
        }
    }

    fn check(value: MaxwellDrawValidationInput) -> (i32, MaxwellDrawValidationResult) {
        let mut output = MaxwellDrawValidationResult::default();
        let status = validate(&value, &mut output);
        (status, output)
    }

    #[test]
    fn non_indexed_draw_extracts_topology_without_index_state() {
        let (status, output) = check(input());
        assert_eq!(status, DRAW_VALIDATION_OK);
        assert_eq!((output.topology, output.instance_subsequent), (4, 1));
        assert_eq!(output.index_element_bytes, 0);
        assert_eq!((output.index_start_address, output.index_end_address), (0, 0));
    }

    #[test]
    fn zero_count_errors_preserve_indexed_and_array_distinction() {
        let mut value = input(); value.count = 0;
        assert_eq!(check(value).0, DRAW_VALIDATION_ZERO_ARRAY_COUNT);
        value.indexed = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_ZERO_INDEXED_COUNT);
    }

    #[test]
    fn prerequisite_validation_order_matches_legacy_path() {
        let mut value = input(); value.count = 0; value.vertex_begin_valid = 0;
        assert_eq!(check(value).0, DRAW_VALIDATION_ZERO_ARRAY_COUNT);
        value.count = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_MISSING_VERTEX_BEGIN);
        value.vertex_begin_valid = 1; value.first_valid = 0;
        assert_eq!(check(value).0, DRAW_VALIDATION_MISSING_ARRAY_FIRST);
        value.indexed = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_MISSING_ELEMENTS_FIRST);
    }

    #[test]
    fn indexed_draw_requires_all_index_state_validity_bits() {
        let mut value = input(); value.indexed = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER);
        value.index_address_valid = 1; value.index_limit_valid = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER);
        value.index_size_valid = 1; value.index_element_size = 1;
        value.index_address = 0x1000; value.index_limit_address = 0x2000;
        assert_eq!(check(value).0, DRAW_VALIDATION_OK);
    }

    #[test]
    fn index_element_enum_maps_to_one_two_and_four_bytes() {
        let mut value = input();
        value.indexed = 1; value.index_address_valid = 1; value.index_limit_valid = 1;
        value.index_size_valid = 1; value.index_address = 0x1000; value.index_limit_address = 0x2000;
        for (format, expected) in [(0, 1), (1, 2), (2, 4)] {
            value.index_element_size = format;
            let (status, output) = check(value);
            assert_eq!(status, DRAW_VALIDATION_OK);
            assert_eq!(output.index_element_bytes, expected);
            assert_eq!(output.index_start_address, 0x1000 + 2 * expected as u64);
            assert_eq!(output.index_end_address, output.index_start_address + 6 * expected as u64);
        }
        value.index_element_size = 3;
        assert_eq!(check(value).0, DRAW_VALIDATION_INVALID_INDEX_ELEMENT_SIZE);
    }

    #[test]
    fn index_address_addition_overflow_is_rejected() {
        let mut value = input();
        value.indexed = 1; value.index_address_valid = 1; value.index_limit_valid = 1;
        value.index_size_valid = 1; value.index_element_size = 2;
        value.index_address = u64::MAX - 1; value.index_limit_address = u64::MAX; value.first = 2;
        assert_eq!(check(value).0, DRAW_VALIDATION_INDEX_ARITHMETIC_OVERFLOW);
    }

    #[test]
    fn exact_limit_end_remains_rejected_conservatively() {
        let mut value = input();
        value.indexed = 1; value.index_address_valid = 1; value.index_limit_valid = 1;
        value.index_size_valid = 1; value.index_element_size = 1;
        value.index_address = 0x1000; value.first = 2; value.count = 6;
        value.index_limit_address = 0x100a;
        assert_eq!(check(value).0, DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT);
    }

    #[test]
    fn end_before_limit_is_accepted_and_range_is_returned() {
        let mut value = input();
        value.indexed = 1; value.index_address_valid = 1; value.index_limit_valid = 1;
        value.index_size_valid = 1; value.index_element_size = 1;
        value.index_address = 0x1000; value.index_limit_address = 0x1011;
        let (status, output) = check(value);
        assert_eq!(status, DRAW_VALIDATION_OK);
        assert_eq!((output.index_start_address, output.index_end_address), (0x1004, 0x1010));
        value.index_limit_address = 0x100f;
        assert_eq!(check(value).0, DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT);
    }

    #[test]
    fn event_limit_is_checked_after_index_range_validation() {
        let mut value = input(); value.draw_count = 256; value.max_draw_count = 256;
        assert_eq!(check(value).0, DRAW_VALIDATION_DRAW_EVENT_LIMIT_EXCEEDED);
        value.indexed = 1;
        assert_eq!(check(value).0, DRAW_VALIDATION_INCOMPLETE_INDEX_BUFFER);
        value.index_address_valid = 1; value.index_limit_valid = 1; value.index_size_valid = 1;
        value.index_element_size = 1; value.index_address = 0x1000; value.index_limit_address = 0x1001;
        assert_eq!(check(value).0, DRAW_VALIDATION_INDEX_EXCEEDS_CONSERVATIVE_LIMIT);
    }

    #[test]
    fn abi_null_pointer_and_layout_contract() {
        assert_eq!(unsafe { peanuts_maxwell_b_validate_draw(core::ptr::null(), core::ptr::null_mut()) },
                   DRAW_VALIDATION_INVALID_POINTER);
        assert!(abi_self_check());
    }

    #[test]
    fn ffi_uses_the_same_checked_validation() {
        let value = input(); let mut output = MaxwellDrawValidationResult::default();
        let status = unsafe { peanuts_maxwell_b_validate_draw(&value, &mut output) };
        assert_eq!(status, DRAW_VALIDATION_OK);
        assert_eq!((output.topology, output.instance_subsequent), (4, 1));
    }
}
