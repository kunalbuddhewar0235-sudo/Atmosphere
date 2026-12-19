//! Rust title-key recovery for authenticated common ES tickets.
//!
//! The common-ticket path uses the user-supplied ticket_commonkey/titlekek
//! revision key, or derives it from ticket_commonkey_source and master_key_##.
//! A parsed-but-unauthenticated ticket cannot be passed to this API.
//!
//! Personalized RSA2048 tickets require a console-specific private-key path
//! and are intentionally rejected here.

use zeroize::Zeroize;

use crate::{
    nca_crypto::{aes128_decrypt_block, SecretKey16},
    ticket::TicketTitleKeyType,
    ticket_pki::AuthenticatedTicket,
};

pub const MAXIMUM_TICKET_KEY_FILE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketKeyError {
    InputTooLarge,
    MissingCommonTitleKey,
    PersonalizedTitleKeyUnsupported,
    MissingTicketCommonKey,
    MissingMasterKey,
    DuplicateKey,
    InvalidKeyHex,
    InvalidKeyMaterial,
}

/// Switch maps common_key_id 0 to master-key revision 0 and every non-zero
/// common_key_id to the preceding revision.
pub const fn master_key_revision_from_common_key_id(common_key_id: u8) -> u8 {
    if common_key_id == 0 { 0 } else { common_key_id - 1 }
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

fn ascii_equal_ignore_case(lhs: &[u8], rhs: &[u8]) -> bool {
    lhs.len() == rhs.len()
        && lhs.iter().zip(rhs).all(|(a, b)| {
            let left = if (b'A'..=b'Z').contains(a) { *a + 32 } else { *a };
            let right = if (b'A'..=b'Z').contains(b) { *b + 32 } else { *b };
            left == right
        })
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn decode_aes128_key(value: &[u8]) -> Result<[u8; 16], TicketKeyError> {
    if value.len() != 32 {
        return Err(TicketKeyError::InvalidKeyHex);
    }
    let mut output = [0u8; 16];
    for index in 0..16 {
        let Some(high) = hex_nibble(value[index * 2]) else {
            output.zeroize();
            return Err(TicketKeyError::InvalidKeyHex);
        };
        let Some(low) = hex_nibble(value[index * 2 + 1]) else {
            output.zeroize();
            return Err(TicketKeyError::InvalidKeyHex);
        };
        output[index] = (high << 4) | low;
    }
    Ok(output)
}

fn validate_key_file_size(contents: &[u8]) -> Result<(), TicketKeyError> {
    if contents.len() > MAXIMUM_TICKET_KEY_FILE_BYTES {
        Err(TicketKeyError::InputTooLarge)
    } else {
        Ok(())
    }
}

fn lookup_optional_key(
    contents: &[u8],
    accepted_names: &[String],
) -> Result<Option<SecretKey16>, TicketKeyError> {
    let mut candidate: Option<[u8; 16]> = None;
    let mut position = 0usize;

    while position < contents.len() {
        let mut line_end = position;
        while line_end < contents.len() && contents[line_end] != b'\n' {
            line_end += 1;
        }
        let line = trim_ascii(&contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' && line[0] != b';' {
            let equals = line.iter().position(|byte| *byte == b'=');
            let name = trim_ascii(match equals {
                Some(index) => &line[..index],
                None => line,
            });
            if accepted_names.iter().any(|expected| ascii_equal_ignore_case(name, expected.as_bytes())) {
                if candidate.is_some() {
                    if let Some(mut existing) = candidate.take() {
                        existing.zeroize();
                    }
                    return Err(TicketKeyError::DuplicateKey);
                }
                let Some(equals) = equals else {
                    return Err(TicketKeyError::InvalidKeyHex);
                };
                candidate = Some(decode_aes128_key(trim_ascii(&line[equals + 1..]))?);
            }
        }
        position = if line_end < contents.len() { line_end + 1 } else { contents.len() };
    }

    candidate
        .map(|mut bytes| {
            let key = SecretKey16::from_bytes(&bytes)
                .map_err(|_| TicketKeyError::InvalidKeyMaterial);
            bytes.zeroize();
            key
        })
        .transpose()
}

fn revision_key_names(revision: u8) -> [String; 2] {
    [
        format!("ticket_commonkey_{revision:02x}"),
        format!("titlekek_{revision:02x}"),
    ]
}

fn source_key_names() -> [String; 2] {
    [
        "ticket_commonkey_source".to_owned(),
        "titlekek_source".to_owned(),
    ]
}

fn master_key_names(revision: u8) -> [String; 1] {
    [format!("master_key_{revision:02x}")]
}

fn resolve_ticket_common_key(
    contents: &[u8],
    revision: u8,
) -> Result<SecretKey16, TicketKeyError> {
    let direct_names = revision_key_names(revision);
    if let Some(direct) = lookup_optional_key(contents, &direct_names)? {
        return Ok(direct);
    }

    let source_names = source_key_names();
    let source = lookup_optional_key(contents, &source_names)?
        .ok_or(TicketKeyError::MissingTicketCommonKey)?;
    let master_names = master_key_names(revision);
    let master = lookup_optional_key(contents, &master_names)?
        .ok_or(TicketKeyError::MissingMasterKey)?;

    // Atmosphere/libpietendo's one-stage AesKeygen operation is AES-128-ECB
    // decryption: derived_key = AES-128-DEC(master_key, ticket_commonkey_source).
    let mut derived = aes128_decrypt_block(master.as_bytes(), source.as_bytes());
    let result = SecretKey16::from_bytes(&derived)
        .map_err(|_| TicketKeyError::InvalidKeyMaterial);
    derived.zeroize();
    result
}

/// Decrypt the 16-byte encrypted common title key from an authenticated ES
/// ticket. The ticket must have passed certificate-chain and signature checks.
/// The returned AES-128 content key is zeroized on drop.
///
/// Only the common AES128_CBC ticket mode is currently supported; in the
/// ticket's existing v2 field encoding this mode's title-key block is
/// decrypted with the revision's ticket_commonkey/titlekek AES-ECB key.
pub fn decrypt_common_ticket_title_key(
    ticket: &AuthenticatedTicket<'_>,
    key_file_contents: &[u8],
) -> Result<SecretKey16, TicketKeyError> {
    validate_key_file_size(key_file_contents)?;
    if ticket.title_key_type() != TicketTitleKeyType::Aes128Cbc {
        return Err(TicketKeyError::PersonalizedTitleKeyUnsupported);
    }

    let encrypted_title_key = ticket
        .encrypted_common_title_key()
        .ok_or(TicketKeyError::MissingCommonTitleKey)?;
    let revision = master_key_revision_from_common_key_id(ticket.common_key_id());
    let titlekek = resolve_ticket_common_key(key_file_contents, revision)?;

    // The ticket carries one AES block. Do not decrypt or materialize any
    // trailing ticket section metadata as key material.
    let mut decrypted = aes128_decrypt_block(titlekek.as_bytes(), encrypted_title_key);
    let result = SecretKey16::from_bytes(&decrypted)
        .map_err(|_| TicketKeyError::InvalidKeyMaterial);
    decrypted.zeroize();
    result
}

pub fn abi_self_check() -> bool {
    MAXIMUM_TICKET_KEY_FILE_BYTES == 1024 * 1024
        && master_key_revision_from_common_key_id(0) == 0
        && master_key_revision_from_common_key_id(1) == 0
        && master_key_revision_from_common_key_id(0x0f) == 0x0e
        && master_key_revision_from_common_key_id(0xff) == 0xfe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_key_ids_to_master_key_revisions() {
        assert_eq!(master_key_revision_from_common_key_id(0), 0);
        assert_eq!(master_key_revision_from_common_key_id(1), 0);
        assert_eq!(master_key_revision_from_common_key_id(2), 1);
        assert_eq!(master_key_revision_from_common_key_id(0x0f), 0x0e);
        assert_eq!(master_key_revision_from_common_key_id(0xff), 0xfe);
    }

    #[test]
    fn reads_direct_ticket_commonkey_or_titlekek_alias() {
        let contents = b"; test keys\nTICKET_COMMONKEY_0E = 000102030405060708090a0b0c0d0e0f\n";
        let names = revision_key_names(0x0e);
        let key = lookup_optional_key(contents, &names).unwrap().unwrap();
        assert_eq!(key.as_bytes(), &core::array::from_fn(|index| index as u8));
    }

    #[test]
    fn rejects_ambiguous_malformed_and_oversized_key_material() {
        let duplicate = b"ticket_commonkey_0e=000102030405060708090a0b0c0d0e0f\ntitlekek_0e=000102030405060708090a0b0c0d0e0f\n";
        assert_eq!(
            lookup_optional_key(duplicate, &revision_key_names(0x0e)).err(),
            Some(TicketKeyError::DuplicateKey)
        );

        let malformed = b"ticket_commonkey_0e=0011\n";
        assert_eq!(
            lookup_optional_key(malformed, &revision_key_names(0x0e)).err(),
            Some(TicketKeyError::InvalidKeyHex)
        );

        let oversized = vec![b'x'; MAXIMUM_TICKET_KEY_FILE_BYTES + 1];
        assert_eq!(
            validate_key_file_size(&oversized),
            Err(TicketKeyError::InputTooLarge)
        );
        assert_eq!(validate_key_file_size(b"ticket_commonkey_0e=0011"), Ok(()));
        assert!(abi_self_check());
    }
}
