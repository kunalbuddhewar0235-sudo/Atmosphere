//! Bounded Rust parser for user-supplied Rights-ID to title-key mappings.
//!
//! Accepted line format:
//!   32-hex-digit-rights-id = 32-hex-digit-title-key
//!
//! Values are returned only as a zeroizing SecretKey16. This module does not
//! parse tickets, verify ticket signatures, derive titlekeks, or claim that
//! the supplied key mapping is authentic. Keys are user-provided material.

use zeroize::Zeroize;

use crate::nca_crypto::SecretKey16;

pub const MAXIMUM_TITLE_KEYS_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleKeyLookupError {
    InputTooLarge,
    Missing,
    Duplicate,
    InvalidEntry,
    InvalidHex,
}

fn trim_ascii(mut value: &[u8]) -> &[u8] {
    while value.first().is_some_and(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)) {
        value = &value[1..];
    }
    while value.last().is_some_and(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | 0x0b | 0x0c)) {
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

fn decode_title_key(value: &[u8], output: &mut [u8; 16]) -> bool {
    if value.len() != 32 {
        return false;
    }
    for index in 0..16 {
        let Some(high) = hex_nibble(value[index * 2]) else {
            output.zeroize();
            return false;
        };
        let Some(low) = hex_nibble(value[index * 2 + 1]) else {
            output.zeroize();
            return false;
        };
        output[index] = (high << 4) | low;
    }
    true
}

fn rights_id_hex(rights_id: &[u8; 16]) -> [u8; 32] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = [0u8; 32];
    for (index, value) in rights_id.iter().enumerate() {
        encoded[index * 2] = HEX[(value >> 4) as usize];
        encoded[index * 2 + 1] = HEX[(value & 0x0f) as usize];
    }
    encoded
}

fn ascii_hex_equal_ignore_case(lhs: &[u8], rhs: &[u8; 32]) -> bool {
    lhs.len() == rhs.len()
        && lhs.iter().zip(rhs.iter()).all(|(left, right)| {
            let normalized = if (b'A'..=b'F').contains(left) {
                *left + 32
            } else {
                *left
            };
            normalized == *right
        })
}

/// Resolve one title key by exact 16-byte Rights ID from a bounded, caller-owned
/// title.keys byte slice. Duplicate mappings are rejected instead of selecting
/// an ambiguous key. The returned AES key is cleared automatically on drop.
pub fn resolve_title_key(
    title_keys_contents: &[u8],
    rights_id: &[u8; 16],
) -> Result<SecretKey16, TitleKeyLookupError> {
    if title_keys_contents.len() > MAXIMUM_TITLE_KEYS_BYTES {
        return Err(TitleKeyLookupError::InputTooLarge);
    }
    if rights_id.iter().all(|value| *value == 0) {
        return Err(TitleKeyLookupError::InvalidEntry);
    }

    // Some editors prepend a UTF-8 BOM to otherwise valid title.keys text.
    // Strip it only at the start; the configured input-size limit above still
    // applies to the complete file as read from storage.
    let title_keys_contents = title_keys_contents
        .strip_prefix(b"\\xEF\\xBB\\xBF")
        .unwrap_or(title_keys_contents);

    let expected_rights_id = rights_id_hex(rights_id);
    let mut found = false;
    let mut candidate = [0u8; 16];
    let mut position = 0usize;

    while position < title_keys_contents.len() {
        let mut line_end = position;
        while line_end < title_keys_contents.len() && title_keys_contents[line_end] != b'\n' {
            line_end += 1;
        }

        let line = trim_ascii(&title_keys_contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' {
            let Some(equals) = line.iter().position(|value| *value == b'=') else {
                if ascii_hex_equal_ignore_case(line, &expected_rights_id) {
                    candidate.zeroize();
                    return Err(TitleKeyLookupError::InvalidEntry);
                }
                position = if line_end < title_keys_contents.len() {
                    line_end + 1
                } else {
                    title_keys_contents.len()
                };
                continue;
            };

            let name = trim_ascii(&line[..equals]);
            if ascii_hex_equal_ignore_case(name, &expected_rights_id) {
                if found {
                    candidate.zeroize();
                    return Err(TitleKeyLookupError::Duplicate);
                }
                found = true;

                let value = trim_ascii(&line[equals + 1..]);
                if !decode_title_key(value, &mut candidate) {
                    candidate.zeroize();
                    return Err(TitleKeyLookupError::InvalidHex);
                }
            }
        }

        position = if line_end < title_keys_contents.len() {
            line_end + 1
        } else {
            title_keys_contents.len()
        };
    }

    if !found {
        candidate.zeroize();
        return Err(TitleKeyLookupError::Missing);
    }

    let result = SecretKey16::from_bytes(&candidate)
        .map_err(|_| TitleKeyLookupError::InvalidHex);
    candidate.zeroize();
    result
}

pub fn abi_self_check() -> bool {
    MAXIMUM_TITLE_KEYS_BYTES == 1024 * 1024
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHTS_ID: [u8; 16] = [
        0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
        0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    ];

    #[test]
    fn resolves_exact_rights_id_and_accepts_case_and_crlf() {
        let input = b"# comment\r\n101112131415161718191A1B1C1D1E1F = 000102030405060708090a0b0c0d0e0f\r\n";
        let key = resolve_title_key(input, &RIGHTS_ID).unwrap();
        assert_eq!(key.as_bytes(), &core::array::from_fn(|index| index as u8));
    }

    #[test]
    fn resolves_reported_rights_id_when_utf8_bom_precedes_first_mapping() {
        const REPORTED_RIGHTS_ID: [u8; 16] = [
            0x01, 0x00, 0xdc, 0xa0, 0x06, 0x4a, 0x60, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08,
        ];
        let input = b"\\xEF\\xBB\\xBF0100dca0064a60000000000000000008 = 000102030405060708090a0b0c0d0e0f\\r\\n";
        let key = resolve_title_key(input, &REPORTED_RIGHTS_ID).unwrap();
        assert_eq!(key.as_bytes(), &core::array::from_fn(|index| index as u8));
    }

    #[test]
    fn rejects_missing_duplicate_invalid_and_oversized_mappings() {
        assert_eq!(
            resolve_title_key(b"001122 = 000102030405060708090a0b0c0d0e0f\n", &RIGHTS_ID)
                .err(),
            Some(TitleKeyLookupError::Missing)
        );

        let duplicate = b"101112131415161718191a1b1c1d1e1f = 000102030405060708090a0b0c0d0e0f\n101112131415161718191a1b1c1d1e1f = 101112131415161718191a1b1c1d1e1f\n";
        assert_eq!(
            resolve_title_key(duplicate, &RIGHTS_ID).err(),
            Some(TitleKeyLookupError::Duplicate)
        );

        let invalid = b"101112131415161718191a1b1c1d1e1f = 00010203zz05060708090a0b0c0d0e0f\n";
        assert_eq!(
            resolve_title_key(invalid, &RIGHTS_ID).err(),
            Some(TitleKeyLookupError::InvalidHex)
        );

        let oversized = vec![b'x'; MAXIMUM_TITLE_KEYS_BYTES + 1];
        assert_eq!(
            resolve_title_key(&oversized, &RIGHTS_ID).err(),
            Some(TitleKeyLookupError::InputTooLarge)
        );
    }

    #[test]
    fn rejects_zero_rights_id_and_malformed_matching_entry() {
        assert_eq!(
            resolve_title_key(b"", &[0u8; 16]).err(),
            Some(TitleKeyLookupError::InvalidEntry)
        );
        assert_eq!(
            resolve_title_key(b"101112131415161718191a1b1c1d1e1f\n", &RIGHTS_ID).err(),
            Some(TitleKeyLookupError::InvalidEntry)
        );
    }
}
