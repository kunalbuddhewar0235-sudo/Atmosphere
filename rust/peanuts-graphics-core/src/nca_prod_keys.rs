//! Bounded, allocation-free prod.keys parsing in Rust.
//!
//! Only the selected NCA header key or key-area access key is decoded. The
//! parser does not derive keys, decrypt NCA data, resolve title rights or
//! implement AES. Secret outputs are cleared on entry and on every failure.

use core::{mem, ptr, sync::atomic::{compiler_fence, Ordering}};

pub const MAXIMUM_PROD_KEYS_BYTES: usize = 1024 * 1024;
pub const PROD_KEYS_SIZE_VALID: i32 = 0;
pub const PROD_KEYS_SIZE_INVALID: i32 = 1;
pub const PROD_KEYS_SIZE_TOO_LARGE: i32 = 2;

/// Validate a selected document length before the platform adapter allocates
/// or reads it. Rust is the single source of truth for the text-input ceiling.
#[no_mangle]
pub extern "C" fn peanuts_nca_prod_keys_validate_size(size: u64) -> i32 {
    if size == 0 {
        PROD_KEYS_SIZE_INVALID
    } else if size > MAXIMUM_PROD_KEYS_BYTES as u64 {
        PROD_KEYS_SIZE_TOO_LARGE
    } else {
        PROD_KEYS_SIZE_VALID
    }
}

#[no_mangle]
pub extern "C" fn peanuts_nca_prod_keys_maximum_bytes() -> u64 {
    MAXIMUM_PROD_KEYS_BYTES as u64
}
pub const HEADER_KEY_BYTES: usize = 32;
pub const KEY_AREA_KEY_BYTES: usize = 16;
pub const KEY_GENERATION_COUNT: u8 = 32;

pub const HEADER_KEY_OK: i32 = 0;
pub const HEADER_KEY_INVALID_INPUT: i32 = 1;
pub const HEADER_KEY_INPUT_TOO_LARGE: i32 = 2;
pub const HEADER_KEY_MISSING: i32 = 3;
pub const HEADER_KEY_DUPLICATE: i32 = 4;
pub const HEADER_KEY_INVALID_HEX: i32 = 5;

pub const KEY_AREA_OK: i32 = 0;
pub const KEY_AREA_INVALID_INPUT: i32 = 1;
pub const KEY_AREA_INPUT_TOO_LARGE: i32 = 2;
pub const KEY_AREA_INVALID_INDEX: i32 = 3;
pub const KEY_AREA_UNSUPPORTED_GENERATION: i32 = 4;
pub const KEY_AREA_MISSING: i32 = 5;
pub const KEY_AREA_DUPLICATE: i32 = 6;
pub const KEY_AREA_INVALID_HEX: i32 = 7;

fn secure_zero(bytes: &mut [u8]) {
    for byte in bytes {
        // Volatile stores prevent the compiler from eliding secret clearing.
        unsafe { ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

unsafe fn secure_zero_raw(destination: *mut u8, capacity: usize) {
    if destination.is_null() {
        return;
    }
    for offset in 0..capacity {
        unsafe { ptr::write_volatile(destination.add(offset), 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

fn is_trim_space(value: u8) -> bool {
    matches!(value, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(|byte| is_trim_space(*byte)) {
        value = &value[1..];
    }
    while value.last().is_some_and(|byte| is_trim_space(*byte)) {
        value = &value[..value.len() - 1];
    }
    value
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn decode_hex<const N: usize>(value: &[u8], output: &mut [u8; N]) -> bool {
    if value.len() != N * 2 {
        secure_zero(output);
        return false;
    }
    for index in 0..N {
        let Some(high) = hex_nibble(value[index * 2]) else {
            secure_zero(output);
            return false;
        };
        let Some(low) = hex_nibble(value[index * 2 + 1]) else {
            secure_zero(output);
            return false;
        };
        output[index] = (high << 4) | low;
    }
    true
}

/// Secret-owning Rust wrapper for a parsed 32-byte NCA header key.
/// It intentionally does not implement Clone, Copy, Debug or serialization.
pub struct NcaHeaderKey([u8; HEADER_KEY_BYTES]);

impl NcaHeaderKey {
    pub fn as_bytes(&self) -> &[u8; HEADER_KEY_BYTES] {
        &self.0
    }
}

impl Drop for NcaHeaderKey {
    fn drop(&mut self) {
        secure_zero(&mut self.0);
    }
}

/// Secret-owning Rust wrapper for an NCA key-area access key.
pub struct KeyAreaAccessKey([u8; KEY_AREA_KEY_BYTES]);

impl KeyAreaAccessKey {
    pub fn as_bytes(&self) -> &[u8; KEY_AREA_KEY_BYTES] {
        &self.0
    }
}

impl Drop for KeyAreaAccessKey {
    fn drop(&mut self) {
        secure_zero(&mut self.0);
    }
}

/// Parse a bounded prod.keys buffer into a zeroizing Rust-owned NCA header key.
pub fn parse_header_key_safe(contents: &[u8]) -> Result<NcaHeaderKey, i32> {
    if contents.len() > MAXIMUM_PROD_KEYS_BYTES {
        return Err(HEADER_KEY_INPUT_TOO_LARGE);
    }
    parse_header_key(contents).map(NcaHeaderKey)
}

/// Parse a bounded prod.keys buffer into a zeroizing Rust-owned key-area
/// access key for the requested application/ocean/system key index and NCA
/// effective key generation. The filename suffix is the corresponding
/// zero-based master-key revision: max(effective_generation - 1, 0).
pub fn parse_key_area_access_key_safe(
    contents: &[u8],
    key_index: u8,
    effective_generation: u8,
) -> Result<KeyAreaAccessKey, i32> {
    if contents.len() > MAXIMUM_PROD_KEYS_BYTES {
        return Err(KEY_AREA_INPUT_TOO_LARGE);
    }
    parse_key_area_key(contents, key_index, effective_generation).map(KeyAreaAccessKey)
}

fn parse_header_key(contents: &[u8]) -> Result<[u8; HEADER_KEY_BYTES], i32> {
    let mut found = false;
    let mut candidate = [0u8; HEADER_KEY_BYTES];
    let mut position = 0usize;

    while position < contents.len() {
        let mut line_end = position;
        while line_end < contents.len() && contents[line_end] != b'\n' {
            line_end += 1;
        }
        let line = trim_ascii(&contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' {
            let equals = line.iter().position(|value| *value == b'=');
            let name = trim_ascii(match equals {
                Some(index) => &line[..index],
                None => line,
            });
            if name == b"header_key" {
                if found {
                    secure_zero(&mut candidate);
                    return Err(HEADER_KEY_DUPLICATE);
                }
                found = true;
                let Some(equals_index) = equals else {
                    secure_zero(&mut candidate);
                    return Err(HEADER_KEY_INVALID_HEX);
                };
                let value = trim_ascii(&line[equals_index + 1..]);
                if !decode_hex(value, &mut candidate) {
                    return Err(HEADER_KEY_INVALID_HEX);
                }
            }
        }
        position = if line_end < contents.len() {
            line_end + 1
        } else {
            contents.len()
        };
    }

    if !found {
        secure_zero(&mut candidate);
        return Err(HEADER_KEY_MISSING);
    }
    Ok(candidate)
}

fn ascii_equal_ignore_case(lhs: &[u8], rhs: &[u8]) -> bool {
    lhs.len() == rhs.len()
        && lhs.iter().zip(rhs).all(|(a, b)| {
            let left = if (b'A'..=b'Z').contains(a) { *a + 32 } else { *a };
            let right = if (b'A'..=b'Z').contains(b) { *b + 32 } else { *b };
            left == right
        })
}

/// Convert the NCA header's effective key generation to the master-key
/// revision represented by the prod.keys key-area suffix.
///
/// NCA generations 0 and 1 both use master-key revision 0. For all later
/// generations, the revision is one less than the effective NCA generation.
/// This mirrors Atmosphère SPL's GenerateAesKek path, which applies
/// max(generation - 1, KeyGeneration_1_0_0).
pub const fn nca_key_area_master_key_revision(effective_generation: u8) -> Option<u8> {
    if effective_generation >= KEY_GENERATION_COUNT {
        None
    } else if effective_generation <= 1 {
        Some(0)
    } else {
        Some(effective_generation - 1)
    }
}

fn expected_key_area_name(key_index: u8, master_key_revision: u8) -> ([u8; 40], usize) {
    const PREFIX: &[u8] = b"key_area_key_";
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let kind: &[u8] = match key_index {
        0 => b"application",
        1 => b"ocean",
        _ => b"system",
    };
    let mut expected = [0u8; 40];
    let mut length = 0usize;
    expected[length..length + PREFIX.len()].copy_from_slice(PREFIX);
    length += PREFIX.len();
    expected[length..length + kind.len()].copy_from_slice(kind);
    length += kind.len();
    expected[length] = b'_';
    length += 1;
    expected[length] = HEX[(master_key_revision >> 4) as usize];
    expected[length + 1] = HEX[(master_key_revision & 0x0f) as usize];
    (expected, length + 2)
}

fn parse_key_area_key(
    contents: &[u8],
    key_index: u8,
    effective_generation: u8,
) -> Result<[u8; KEY_AREA_KEY_BYTES], i32> {
    if key_index >= 3 {
        return Err(KEY_AREA_INVALID_INDEX);
    }
    let Some(master_key_revision) =
        nca_key_area_master_key_revision(effective_generation)
    else {
        return Err(KEY_AREA_UNSUPPORTED_GENERATION);
    };

    let (expected, expected_length) =
        expected_key_area_name(key_index, master_key_revision);
    let expected = &expected[..expected_length];
    let mut found = false;
    let mut candidate = [0u8; KEY_AREA_KEY_BYTES];
    let mut position = 0usize;

    while position < contents.len() {
        let mut line_end = position;
        while line_end < contents.len() && contents[line_end] != b'\n' {
            line_end += 1;
        }
        let line = trim_ascii(&contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' {
            let equals = line.iter().position(|value| *value == b'=');
            let name = trim_ascii(match equals {
                Some(index) => &line[..index],
                None => line,
            });
            if ascii_equal_ignore_case(name, expected) {
                if found {
                    secure_zero(&mut candidate);
                    return Err(KEY_AREA_DUPLICATE);
                }
                found = true;
                let Some(equals_index) = equals else {
                    secure_zero(&mut candidate);
                    return Err(KEY_AREA_INVALID_HEX);
                };
                let value = trim_ascii(&line[equals_index + 1..]);
                if !decode_hex(value, &mut candidate) {
                    return Err(KEY_AREA_INVALID_HEX);
                }
            }
        }
        position = if line_end < contents.len() {
            line_end + 1
        } else {
            contents.len()
        };
    }

    if !found {
        secure_zero(&mut candidate);
        return Err(KEY_AREA_MISSING);
    }
    Ok(candidate)
}

/// Parse only the exact, case-sensitive `header_key` entry.
///
/// # Safety
/// Non-null pointers must reference the declared readable/writable spans. The
/// output span must not overlap the input span; it is cleared before parsing.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_header_key_parse_prod_keys(
    contents: *const u8,
    size: usize,
    output: *mut u8,
    output_capacity: usize,
) -> i32 {
    unsafe { secure_zero_raw(output, output_capacity) };
    if contents.is_null() || output.is_null() || output_capacity < HEADER_KEY_BYTES {
        return HEADER_KEY_INVALID_INPUT;
    }
    if size > MAXIMUM_PROD_KEYS_BYTES {
        return HEADER_KEY_INPUT_TOO_LARGE;
    }

    let input = unsafe { core::slice::from_raw_parts(contents, size) };
    match parse_header_key(input) {
        Ok(mut key) => {
            unsafe { ptr::copy_nonoverlapping(key.as_ptr(), output, key.len()) };
            secure_zero(&mut key);
            HEADER_KEY_OK
        }
        Err(error) => error,
    }
}

/// Parse the selected application/ocean/system key-area access key.
///
/// # Safety
/// Non-null pointers must reference the declared readable/writable spans. The
/// output span must not overlap the input span; it is cleared before parsing.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_key_area_key_parse_prod_keys(
    contents: *const u8,
    size: usize,
    key_index: u8,
    effective_generation: u8,
    output: *mut u8,
    output_capacity: usize,
) -> i32 {
    unsafe { secure_zero_raw(output, output_capacity) };
    if contents.is_null() || output.is_null() || output_capacity < KEY_AREA_KEY_BYTES {
        return KEY_AREA_INVALID_INPUT;
    }
    if size > MAXIMUM_PROD_KEYS_BYTES {
        return KEY_AREA_INPUT_TOO_LARGE;
    }

    let input = unsafe { core::slice::from_raw_parts(contents, size) };
    match parse_key_area_key(input, key_index, effective_generation) {
        Ok(mut key) => {
            unsafe { ptr::copy_nonoverlapping(key.as_ptr(), output, key.len()) };
            secure_zero(&mut key);
            KEY_AREA_OK
        }
        Err(error) => error,
    }
}

/// Explicitly clear a caller-owned secret-key buffer using volatile writes.
///
/// # Safety
/// A non-null pointer must reference `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn peanuts_nca_secure_clear_key(
    output: *mut u8,
    capacity: usize,
) {
    unsafe { secure_zero_raw(output, capacity) };
}

pub fn abi_self_check() -> bool {
    mem::size_of::<usize>() == 8
        && HEADER_KEY_BYTES == 32
        && KEY_AREA_KEY_BYTES == 16
        && MAXIMUM_PROD_KEYS_BYTES == 1024 * 1024
        && peanuts_nca_prod_keys_validate_size(0) == PROD_KEYS_SIZE_INVALID
        && peanuts_nca_prod_keys_validate_size(1) == PROD_KEYS_SIZE_VALID
        && peanuts_nca_prod_keys_validate_size(MAXIMUM_PROD_KEYS_BYTES as u64) == PROD_KEYS_SIZE_VALID
        && peanuts_nca_prod_keys_validate_size(MAXIMUM_PROD_KEYS_BYTES as u64 + 1) == PROD_KEYS_SIZE_TOO_LARGE
        && peanuts_nca_prod_keys_maximum_bytes() == MAXIMUM_PROD_KEYS_BYTES as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(values: &[u8]) -> Vec<u8> {
        values.to_vec()
    }

    #[test]
    fn safe_rust_key_wrappers_return_selected_material_and_validate_bounds() {
        let header = b"header_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
        let parsed_header = parse_header_key_safe(header).unwrap();
        assert_eq!(parsed_header.as_bytes(), &core::array::from_fn(|i| i as u8));

        let area = b"key_area_key_system_02 = 202122232425262728292a2b2c2d2e2f\n";
        let parsed_area = parse_key_area_access_key_safe(area, 2, 3).unwrap();
        assert_eq!(
            parsed_area.as_bytes(),
            &core::array::from_fn(|i| 0x20 + i as u8)
        );

        let oversized = vec![b'x'; MAXIMUM_PROD_KEYS_BYTES + 1];
        assert_eq!(
            parse_header_key_safe(&oversized).err(),
            Some(HEADER_KEY_INPUT_TOO_LARGE)
        );
        assert_eq!(
            parse_key_area_access_key_safe(&oversized, 2, 3).err(),
            Some(KEY_AREA_INPUT_TOO_LARGE)
        );
    }

    #[test]
    fn parses_header_key_with_comments_whitespace_and_crlf() {
        let input = b"# a comment\nmaster_key_00 = ignored\n  header_key \t= 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f \r\n";
        let mut key = parse_header_key(input).unwrap();
        let expected: [u8; HEADER_KEY_BYTES] = core::array::from_fn(|index| index as u8);
        assert_eq!(key, expected);
        secure_zero(&mut key);
        assert!(abi_self_check());
    }

    #[test]
    fn header_key_name_is_case_sensitive_and_duplicate_is_rejected() {
        assert_eq!(parse_header_key(b"HEADER_KEY = 0000\n"), Err(HEADER_KEY_MISSING));
        let input = b"header_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\nheader_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
        assert_eq!(parse_header_key(input), Err(HEADER_KEY_DUPLICATE));
    }

    #[test]
    fn rejects_bad_header_key_hex_and_missing_equals() {
        assert_eq!(parse_header_key(b"header_key = 001122zz\n"), Err(HEADER_KEY_INVALID_HEX));
        assert_eq!(parse_header_key(b"header_key\n"), Err(HEADER_KEY_INVALID_HEX));
        assert_eq!(parse_header_key(b"master_key_00 = 0000\n"), Err(HEADER_KEY_MISSING));
    }

    #[test]
    fn parses_all_key_area_classes_case_insensitively() {
        let input = b"master_key_03 = ignored\nkey_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\nkey_area_key_ocean_02 = 101112131415161718191a1b1c1d1e1f\nKEY_AREA_KEY_SYSTEM_02 = 202122232425262728292a2b2c2d2e2f\n";
        for index in 0..3 {
            let key = parse_key_area_key(input, index, 3).unwrap();
            let expected: [u8; KEY_AREA_KEY_BYTES] =
                core::array::from_fn(|offset| index * 0x10 + offset as u8);
            assert_eq!(key, expected);
        }
    }

    #[test]
    fn nca_generation_selects_zero_based_master_key_revision_suffix() {
        assert_eq!(nca_key_area_master_key_revision(0), Some(0));
        assert_eq!(nca_key_area_master_key_revision(1), Some(0));
        assert_eq!(nca_key_area_master_key_revision(2), Some(1));
        assert_eq!(nca_key_area_master_key_revision(8), Some(7));
        assert_eq!(nca_key_area_master_key_revision(31), Some(30));
        assert_eq!(nca_key_area_master_key_revision(32), None);

        let input = b"key_area_key_application_07 = 000102030405060708090a0b0c0d0e0f\nkey_area_key_application_08 = 101112131415161718191a1b1c1d1e1f\n";
        let selected = parse_key_area_key(input, 0, 8).unwrap();
        let expected: [u8; KEY_AREA_KEY_BYTES] =
            core::array::from_fn(|index| index as u8);
        assert_eq!(selected, expected);

        // Generations zero and one both use the original master-key revision.
        let legacy = b"key_area_key_application_00 = 101112131415161718191a1b1c1d1e1f\n";
        let legacy_expected: [u8; KEY_AREA_KEY_BYTES] =
            core::array::from_fn(|index| 0x10 + index as u8);
        assert_eq!(parse_key_area_key(legacy, 0, 0).unwrap(), legacy_expected);
        assert_eq!(parse_key_area_key(legacy, 0, 1).unwrap(), legacy_expected);
    }

    #[test]
    fn key_area_selection_rejects_invalid_index_and_generation() {
        let input = b"key_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\n";
        assert_eq!(parse_key_area_key(input, 3, 3), Err(KEY_AREA_INVALID_INDEX));
        assert_eq!(parse_key_area_key(input, 0, 32), Err(KEY_AREA_UNSUPPORTED_GENERATION));
        assert_eq!(parse_key_area_key(input, 0, 4), Err(KEY_AREA_MISSING));
    }

    #[test]
    fn key_area_duplicate_and_invalid_hex_are_rejected() {
        let duplicate = b"key_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\nkey_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\n";
        assert_eq!(parse_key_area_key(duplicate, 0, 3), Err(KEY_AREA_DUPLICATE));
        assert_eq!(
            parse_key_area_key(b"key_area_key_application_02 = 001122zz445566778899aabbccddeeff\n", 0, 3),
            Err(KEY_AREA_INVALID_HEX)
        );
    }

    #[test]
    fn ffi_clears_output_on_failure_and_writes_only_selected_key() {
        let input = b"header_key = 000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f\n";
        let mut output = [0xA5u8; 40];
        let status = unsafe {
            peanuts_nca_header_key_parse_prod_keys(
                input.as_ptr(), input.len(), output.as_mut_ptr(), output.len()
            )
        };
        assert_eq!(status, HEADER_KEY_OK);
        let expected: [u8; HEADER_KEY_BYTES] = core::array::from_fn(|index| index as u8);
        assert_eq!(&output[..HEADER_KEY_BYTES], &expected);
        assert!(output[HEADER_KEY_BYTES..].iter().all(|byte| *byte == 0));

        output.fill(0xA5);
        let invalid = b"header_key = 00zz\n";
        let status = unsafe {
            peanuts_nca_header_key_parse_prod_keys(
                invalid.as_ptr(), invalid.len(), output.as_mut_ptr(), output.len()
            )
        };
        assert_eq!(status, HEADER_KEY_INVALID_HEX);
        assert!(output.iter().all(|byte| *byte == 0));

        output.fill(0xA5);
        unsafe { peanuts_nca_secure_clear_key(output.as_mut_ptr(), output.len()) };
        assert!(output.iter().all(|byte| *byte == 0));
    }


    #[test]
    fn key_area_ffi_clears_output_on_failure_and_copies_only_selected_key() {
        let input = b"key_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\n";
        let mut output = [0xA5u8; 24];
        let status = unsafe {
            peanuts_nca_key_area_key_parse_prod_keys(
                input.as_ptr(), input.len(), 0, 3, output.as_mut_ptr(), output.len()
            )
        };
        assert_eq!(status, KEY_AREA_OK);
        let expected: [u8; KEY_AREA_KEY_BYTES] =
            core::array::from_fn(|index| index as u8);
        assert_eq!(&output[..KEY_AREA_KEY_BYTES], &expected);
        assert!(output[KEY_AREA_KEY_BYTES..].iter().all(|byte| *byte == 0));

        output.fill(0xA5);
        let status = unsafe {
            peanuts_nca_key_area_key_parse_prod_keys(
                input.as_ptr(), input.len(), 3, 3, output.as_mut_ptr(), output.len()
            )
        };
        assert_eq!(status, KEY_AREA_INVALID_INDEX);
        assert!(output.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn rejects_oversized_inputs_before_borrowing_them() {
        let oversized = bytes(&vec![b'x'; MAXIMUM_PROD_KEYS_BYTES + 1]);
        assert_eq!(parse_header_key(&oversized), Err(HEADER_KEY_MISSING));
        let output = &mut [0xA5u8; HEADER_KEY_BYTES];
        let status = unsafe {
            peanuts_nca_header_key_parse_prod_keys(
                oversized.as_ptr(), oversized.len(), output.as_mut_ptr(), output.len()
            )
        };
        assert_eq!(status, HEADER_KEY_INPUT_TOO_LARGE);
        assert!(output.iter().all(|byte| *byte == 0));
    }
}
