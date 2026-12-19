//! Rust title-key recovery for authenticated common ES tickets.
//!
//! The common-ticket path uses the user-supplied ticket_commonkey/titlekek
//! revision key, or derives it from ticket_commonkey_source and master_key_##.
//! A parsed-but-unauthenticated ticket cannot be passed to this API.
//!
//! Personalized RSA2048 tickets require a console-specific private-key path
//! and are intentionally rejected here.

use rsa::{
    oaep::Oaep,
    rand_core::OsRng,
    BigUint,
    RsaPrivateKey,
};
use sha2::Sha256;
use zeroize::Zeroize;

use crate::{
    nca_crypto::{aes128_decrypt_block, SecretKey16},
    ticket::TicketTitleKeyType,
    ticket_pki::AuthenticatedTicket,
};

pub const MAXIMUM_TICKET_KEY_FILE_BYTES: usize = 1024 * 1024;
pub const ETICKET_RSA_KEYPAIR_BYTES: usize = 0x210;
pub const ETICKET_RSA_PRIVATE_EXPONENT_BYTES: usize = 0x100;
pub const ETICKET_RSA_MODULUS_BYTES: usize = 0x100;
pub const ETICKET_RSA_PUBLIC_EXPONENT_BYTES: usize = 4;
pub const ETICKET_RSA_RESERVED_BYTES: usize = 0x0c;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketKeyError {
    InputTooLarge,
    MissingCommonTitleKey,
    PersonalizedTitleKeyUnsupported,
    MissingEticketRsaKeypair,
    InvalidEticketRsaKeypair,
    PersonalizedTitleKeyDecryptionFailed,
    InvalidDecryptedTitleKeyLength,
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

/// Parse the caller-provided 0x210-byte `eticket_rsa_keypair` record.
/// Layout: 0x100-byte private exponent D, 0x100-byte modulus N, 4-byte
/// big-endian public exponent E, and 0x0c reserved bytes. The secret D bytes
/// are copied into RustCrypto's zeroizing private-key type and the temporary
/// record is zeroized before returning.
fn parse_eticket_rsa_keypair(
    contents: &[u8],
) -> Result<RsaPrivateKey, TicketKeyError> {
    validate_key_file_size(contents)?;
    let mut candidate: Option<[u8; ETICKET_RSA_KEYPAIR_BYTES]> = None;
    let mut position = 0usize;

    while position < contents.len() {
        let mut line_end = position;
        while line_end < contents.len() && contents[line_end] != b'\\n' {
            line_end += 1;
        }
        let line = trim_ascii(&contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' && line[0] != b';' {
            let equals = line.iter().position(|byte| *byte == b'=');
            let name = trim_ascii(match equals {
                Some(index) => &line[..index],
                None => line,
            });
            if ascii_equal_ignore_case(name, b"eticket_rsa_keypair") {
                if candidate.is_some() {
                    if let Some(mut existing) = candidate.take() {
                        existing.zeroize();
                    }
                    return Err(TicketKeyError::DuplicateKey);
                }
                let Some(equals) = equals else {
                    return Err(TicketKeyError::InvalidKeyHex);
                };
                candidate = Some(decode_eticket_rsa_keypair(
                    trim_ascii(&line[equals + 1..]),
                )?);
            }
        }
        position = if line_end < contents.len() { line_end + 1 } else { contents.len() };
    }

    let mut record = candidate.ok_or(TicketKeyError::MissingEticketRsaKeypair)?;
    let d = BigUint::from_bytes_be(&record[..ETICKET_RSA_PRIVATE_EXPONENT_BYTES]);
    let n_start = ETICKET_RSA_PRIVATE_EXPONENT_BYTES;
    let n_end = n_start + ETICKET_RSA_MODULUS_BYTES;
    let n = BigUint::from_bytes_be(&record[n_start..n_end]);
    let e_start = n_end;
    let e_end = e_start + ETICKET_RSA_PUBLIC_EXPONENT_BYTES;
    let e = BigUint::from_bytes_be(&record[e_start..e_end]);

    // Nintendo's exported key record uses public exponent 65537. Reject
    // malformed key material before RustCrypto attempts private-key setup.
    if record[..ETICKET_RSA_PRIVATE_EXPONENT_BYTES].iter().all(|byte| *byte == 0)
        || record[n_start] & 0x80 == 0
        || record[n_end - 1] & 1 == 0
        || record[e_start..e_end] != [0x00, 0x01, 0x00, 0x01]
        || !record[e_end..].iter().all(|byte| *byte == 0)
        || d >= n
    {
        record.zeroize();
        return Err(TicketKeyError::InvalidEticketRsaKeypair);
    }

    record.zeroize();
    RsaPrivateKey::from_components(n, e, d, Vec::new())
        .map_err(|_| TicketKeyError::InvalidEticketRsaKeypair)
}

fn decode_eticket_rsa_keypair(
    value: &[u8],
) -> Result<[u8; ETICKET_RSA_KEYPAIR_BYTES], TicketKeyError> {
    if value.len() != ETICKET_RSA_KEYPAIR_BYTES * 2 {
        return Err(TicketKeyError::InvalidKeyHex);
    }
    let mut output = [0u8; ETICKET_RSA_KEYPAIR_BYTES];
    for index in 0..ETICKET_RSA_KEYPAIR_BYTES {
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

/// Decrypt a personalized RSA-2048 ticket title-key block with the
/// user-supplied console-specific `eticket_rsa_keypair`.
///
/// The RSA private operation is blinded and performed by RustCrypto. OAEP uses
/// SHA-256 for both the primary hash and MGF1 with the standard empty label.
/// Only a 16-byte plaintext is accepted; all error cases share one failure
/// result so the caller cannot distinguish padding failure from bad ciphertext.
fn decrypt_personalized_title_key_block(
    ciphertext: &[u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE],
    key_file_contents: &[u8],
) -> Result<SecretKey16, TicketKeyError> {
    let private_key = parse_eticket_rsa_keypair(key_file_contents)?;
    let mut rng = OsRng;
    let mut plaintext = private_key
        .decrypt_blinded(&mut rng, Oaep::new::<Sha256>(), ciphertext)
        .map_err(|_| TicketKeyError::PersonalizedTitleKeyDecryptionFailed)?;
    if plaintext.len() != crate::ticket::TICKET_COMMON_TITLE_KEY_SIZE {
        plaintext.zeroize();
        return Err(TicketKeyError::InvalidDecryptedTitleKeyLength);
    }
    let result = SecretKey16::from_bytes(&plaintext)
        .map_err(|_| TicketKeyError::InvalidDecryptedTitleKeyLength);
    plaintext.zeroize();
    result
}

/// Recover the title key from an authenticated personalized RSA2048 ticket.
/// The ticket must already have passed ES certificate-chain and signature
/// verification. Only caller-owned console key material is used.
pub fn decrypt_personalized_ticket_title_key(
    ticket: &AuthenticatedTicket<'_>,
    key_file_contents: &[u8],
) -> Result<SecretKey16, TicketKeyError> {
    validate_key_file_size(key_file_contents)?;
    if ticket.title_key_type() != TicketTitleKeyType::Rsa2048 {
        return Err(TicketKeyError::PersonalizedTitleKeyUnsupported);
    }
    let ciphertext = ticket
        .personalized_title_key_ciphertext()
        .ok_or(TicketKeyError::PersonalizedTitleKeyUnsupported)?;
    decrypt_personalized_title_key_block(ciphertext, key_file_contents)
}

pub fn abi_self_check() -> bool {
    MAXIMUM_TICKET_KEY_FILE_BYTES == 1024 * 1024
        && ETICKET_RSA_KEYPAIR_BYTES == 0x210
        && ETICKET_RSA_PRIVATE_EXPONENT_BYTES == 0x100
        && ETICKET_RSA_MODULUS_BYTES == 0x100
        && ETICKET_RSA_PUBLIC_EXPONENT_BYTES == 4
        && ETICKET_RSA_RESERVED_BYTES == 0x0c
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
