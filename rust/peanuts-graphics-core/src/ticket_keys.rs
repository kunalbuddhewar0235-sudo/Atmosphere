//! Switch ticket title-key recovery with explicit authentication boundaries.
//!
//! AuthenticatedTicket helpers verify/require ticket PKI before returning a
//! content key. ParsedTicket compatibility helpers do not authenticate the
//! ticket; callers must keep that path distinct and enforce the NCA's own
//! header signature, CNMT hash and section-integrity gates.
//!
//! The common-ticket path uses the user-supplied ticket_commonkey/titlekek
//! revision key, or derives it from ticket_commonkey_source and master_key_##.
//! A parsed-but-unauthenticated ticket cannot be passed to this API.
//!
//! Personalized RSA2048 tickets use the console-specific private key supplied
//! by the caller. RSA private operations use RustCrypto RSA 0.10, whose
//! crypto-bigint implementation incorporates the constant-time mitigations
//! tracked by RUSTSEC-2023-0071.

use rsa::{BoxedUint, PrivateKey};
use rsa::sha2::Sha256;
use zeroize::Zeroize;

use crate::{
    nca_crypto::{aes128_decrypt_block, SecretKey16},
    ticket::{ParsedTicket, TicketTitleKeyType},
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

/// Compatibility rule used by Switch ticket importers for fake-signed
/// tickets: if common_key_id is zero and the signature begins with eight
/// 0xff bytes, Rights-ID byte 15 carries the key generation for generations
/// >= 3. This is deliberately restricted to unverified package-ticket
/// fallback. Authenticated tickets continue to use their signed common_key_id.
pub(crate) fn common_key_generation_from_parsed_ticket(ticket: &ParsedTicket<'_>) -> u8 {
    let common_key_id = ticket.common_key_id();
    if common_key_id == 0
        && ticket.signature().get(..8)
            .is_some_and(|prefix| prefix.iter().all(|byte| *byte == 0xff))
    {
        let rights_id_generation = ticket.rights_id()[15];
        if rights_id_generation >= 0x03 {
            return rights_id_generation;
        }
    }
    common_key_id
}

/// Decrypt the 16-byte encrypted common title key from a structurally
/// parsed but **not necessarily authenticated** ticket.
///
/// This is the compatibility path used for package-embedded fake-signed
/// common tickets. It does not verify the ticket signature or certificate
/// chain and must never be treated as an AuthenticatedTicket capability.
/// Callers must retain the separate NCA header Sign1, CNMT content-hash and
/// filesystem-section integrity gates before trusting content decrypted with
/// this candidate key. The returned AES-128 key is zeroized on drop.
///
/// Only the common AES128_CBC ticket mode is supported here; the ticket's
/// encrypted title-key block is decrypted with the resolved
/// ticket_commonkey/titlekek AES-ECB key.
pub(crate) fn decrypt_common_ticket_title_key_from_parsed(
    ticket: &crate::ticket::ParsedTicket<'_>,
    key_file_contents: &[u8],
) -> Result<SecretKey16, TicketKeyError> {
    validate_key_file_size(key_file_contents)?;
    if ticket.title_key_type() != TicketTitleKeyType::Aes128Cbc {
        return Err(TicketKeyError::PersonalizedTitleKeyUnsupported);
    }

    let encrypted_title_key = ticket
        .encrypted_common_title_key()
        .ok_or(TicketKeyError::MissingCommonTitleKey)?;
    let common_key_generation = common_key_generation_from_parsed_ticket(ticket);
    let revision = master_key_revision_from_common_key_id(common_key_generation);
    let titlekek = resolve_ticket_common_key(key_file_contents, revision)?;

    // The ticket carries one AES block. Do not decrypt or materialize any
    // trailing ticket section metadata as key material.
    let mut decrypted = aes128_decrypt_block(titlekek.as_bytes(), encrypted_title_key);
    let result = SecretKey16::from_bytes(&decrypted)
        .map_err(|_| TicketKeyError::InvalidKeyMaterial);
    decrypted.zeroize();
    result
}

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
) -> Result<PrivateKey, TicketKeyError> {
    validate_key_file_size(contents)?;
    let mut candidate: Option<[u8; ETICKET_RSA_KEYPAIR_BYTES]> = None;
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
    let n_start = ETICKET_RSA_PRIVATE_EXPONENT_BYTES;
    let n_end = n_start + ETICKET_RSA_MODULUS_BYTES;
    let e_start = n_end;
    let e_end = e_start + ETICKET_RSA_PUBLIC_EXPONENT_BYTES;

    // Nintendo's exported key record uses public exponent 65537. Reject
    // malformed key material before constant-time private-key construction.
    if record[..ETICKET_RSA_PRIVATE_EXPONENT_BYTES].iter().all(|byte| *byte == 0)
        || record[n_start] & 0x80 == 0
        || record[n_end - 1] & 1 == 0
        || record[e_start..e_end] != [0x00, 0x01, 0x00, 0x01]
    {
        record.zeroize();
        return Err(TicketKeyError::InvalidEticketRsaKeypair);
    }

    // v0.10 uses crypto-bigint fixed-width integers. Widths are derived
    // only from public RSA-2048 parameters. The key-record buffer is wiped
    // regardless of whether component decoding or key validation fails.
    let parsed_key = (|| {
        let d = BoxedUint::from_be_slice(
            &record[..ETICKET_RSA_PRIVATE_EXPONENT_BYTES],
            2048,
        )
        .map_err(|_| TicketKeyError::InvalidEticketRsaKeypair)?;
        let n = BoxedUint::from_be_slice(&record[n_start..n_end], 2048)
            .map_err(|_| TicketKeyError::InvalidEticketRsaKeypair)?;
        let e = BoxedUint::from(65_537u64);
        PrivateKey::from_components(n, e, d, Vec::new())
            .map_err(|_| TicketKeyError::InvalidEticketRsaKeypair)
    })();

    // The 0x0c vendor-reserved suffix is retained for exact record parsing but
    // is not treated as key material or required to be all-zero.
    record.zeroize();
    parsed_key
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
    let mut plaintext = private_key
        .oaep_decrypt::<Sha256>(ciphertext)
        .map_err(|_| TicketKeyError::PersonalizedTitleKeyDecryptionFailed)?;
    if plaintext.len() != crate::ticket::TICKET_COMMON_TITLE_KEY_SIZE {
        // Keep OAEP/payload validation failures indistinguishable to callers.
        plaintext.zeroize();
        return Err(TicketKeyError::PersonalizedTitleKeyDecryptionFailed);
    }
    let result = SecretKey16::from_bytes(&plaintext)
        .map_err(|_| TicketKeyError::PersonalizedTitleKeyDecryptionFailed);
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
    use rsa::traits::PublicKeyParts;

    const TEST_ETICKET_RSA_KEYPAIR_HEX: &str = "45296efc57a4d42651261ab8b48b91deaae3489b4decf2947091133d05efbe60436e4cd4adc98229c3bbe25b8440742987ec51ee831788103b229b7e7c06fe4160709842d2f2a915cd870552b524c4c04c619c4e665dd5ac01c554c736f1a1a38c28e39cd832bc004ecf253ea36008c5c2b531f8416a03cce3670e8c12114fb7c04dd8754c0cba8f6a94d9978a6d7525716b37616a7c33e2284cdab96f334918abb7fea2b76242505dbd8cad9602f31154350e67a94bc996d6ac421672401858f352611fa0d4ed1d07575f7edcc951c864493b5a5779f889f21ed286f3093fedda7f19f7e86fdddf89186988b7b0c8bb430bffd6f732e9609725d6a3c649acb1c3d77f17e1cb617cbb662f620aa79c6e987f26a8b242cd78ece5ddca229896d3bcccc902a2414acd7a5e6da3f7f82c6601453655c44df866046c2ed817a47c21476cfc56828beeaf062a1e50a6871bb6c4577fea15abc576b76a929e6c3d9dab91d0d293463ce487d65c4ddddc99f2a5ad1630b1fc62d4f761575a6e1e5555345636131d1d41a4bc675ff5a6918dc33db42bd75f566c6edbbf4cc0ee2f178f59481750652ad823dfb5400c16d234fca31bca8079f7333b8c1ecf3c7b976ca6eb19c5c58b34163116878360ca415ab4d59c1321d565ab33e256d0c80b5dfa8683b0c12fd2840ea28228b883293d9d8e7030ca52982505a823cc6d5e092d86d34f00010001000000000000000000000000";
    const TEST_PERSONALIZED_TITLE_KEY_CIPHERTEXT_HEX: &str = "9ae78e9d8a9edde7a21c2d665313fa025b23942c27db5fa4da85fa0695d404a826581dd46ca8996206e9d6b29ddb421ed042c8e99322fad55972da433fd392d579d18a863acf4bf6930ca4f6980f3b3929669bb367052d4f2ebb887e8085e32b395794fc9e97143a8179659f2d3e884f7507b30bda99c5ba62fce521095e890cb2ab2326600a79c6f6dadd0b0c55957963410bce56cc91804ecccc888a4f77a7fbda8e82b5340e783d6c4ac2953fddda9d840a29a96540c6d1f26838fe3b526ce7949a70a4f7399040ed305248a08937a68f4878a40759e64d9e240b82e7a42ec0e626bd0aed84c99bae9de56c93c70b16a4b7169282e39a5039b4859086a3f2";

    fn decode_fixture_hex(value: &str) -> Vec<u8> {
        fn nibble(value: u8) -> u8 {
            match value {
                b'0'..=b'9' => value - b'0',
                b'a'..=b'f' => value - b'a' + 10,
                _ => panic!("invalid fixture hex"),
            }
        }
        value
            .as_bytes()
            .chunks_exact(2)
            .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
            .collect()
    }

    fn personalized_key_file() -> Vec<u8> {
        format!(
            "; synthetic test key only\neticket_rsa_keypair = {}\n",
            TEST_ETICKET_RSA_KEYPAIR_HEX
        )
        .into_bytes()
    }

    #[test]
    fn decrypts_personalized_title_key_with_blinded_rsa_oaep_sha256() {
        let key_file = personalized_key_file();
        let private_key = parse_eticket_rsa_keypair(&key_file).unwrap();
        use rsa::traits::PublicKeyParts;
        assert_eq!(private_key.size(), 0x100);
        assert_eq!(private_key.e(), &BoxedUint::from(65_537u64));

        let ciphertext: [u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE] =
            decode_fixture_hex(TEST_PERSONALIZED_TITLE_KEY_CIPHERTEXT_HEX)
                .try_into()
                .unwrap();
        let decrypted =
            decrypt_personalized_title_key_block(&ciphertext, &key_file).unwrap();
        assert_eq!(
            decrypted.as_bytes(),
            &[
                0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87,
                0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe, 0x0f,
            ]
        );
    }

    #[test]
    fn rejects_invalid_or_ambiguous_personalized_rsa_key_material() {
        assert_eq!(
            parse_eticket_rsa_keypair(b"header_key=00\n").err(),
            Some(TicketKeyError::MissingEticketRsaKeypair)
        );

        let duplicate = format!(
            "eticket_rsa_keypair={}\neticket_rsa_keypair={}\n",
            TEST_ETICKET_RSA_KEYPAIR_HEX,
            TEST_ETICKET_RSA_KEYPAIR_HEX
        );
        assert_eq!(
            parse_eticket_rsa_keypair(duplicate.as_bytes()).err(),
            Some(TicketKeyError::DuplicateKey)
        );

        let malformed = format!(
            "eticket_rsa_keypair={}00\n",
            TEST_ETICKET_RSA_KEYPAIR_HEX
        );
        assert_eq!(
            parse_eticket_rsa_keypair(malformed.as_bytes()).err(),
            Some(TicketKeyError::InvalidKeyHex)
        );

        let oversized = vec![b'x'; MAXIMUM_TICKET_KEY_FILE_BYTES + 1];
        assert_eq!(
            parse_eticket_rsa_keypair(&oversized).err(),
            Some(TicketKeyError::InputTooLarge)
        );
    }

    #[test]
    fn accepts_vendor_reserved_bytes_without_treating_them_as_private_key_data() {
        let mut key_record = decode_fixture_hex(TEST_ETICKET_RSA_KEYPAIR_HEX);
        key_record[0x20a..0x210].copy_from_slice(&[0x91; 6]);
        let key_hex = key_record.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let key_file = format!("eticket_rsa_keypair={key_hex}\n");
        assert!(parse_eticket_rsa_keypair(key_file.as_bytes()).is_ok());
        key_record.zeroize();
    }

    #[test]
    fn rejects_tampered_ciphertext_and_non_16_byte_oaep_plaintext() {
        let key_file = personalized_key_file();
        let mut ciphertext: [u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE] =
            decode_fixture_hex(TEST_PERSONALIZED_TITLE_KEY_CIPHERTEXT_HEX)
                .try_into()
                .unwrap();
        ciphertext[0x55] ^= 1;
        assert_eq!(
            decrypt_personalized_title_key_block(&ciphertext, &key_file).err(),
            Some(TicketKeyError::PersonalizedTitleKeyDecryptionFailed)
        );

        let private_key = parse_eticket_rsa_keypair(&key_file).unwrap();
        let public_key = private_key.to_public_key();
        let short_plaintext = [0x42u8; 15];
        let short_ciphertext = public_key
            .oaep_encrypt::<Sha256>(&short_plaintext)
            .unwrap();
        let short_ciphertext: [u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE] =
            short_ciphertext.try_into().unwrap();
        assert_eq!(
            decrypt_personalized_title_key_block(&short_ciphertext, &key_file).err(),
            Some(TicketKeyError::PersonalizedTitleKeyDecryptionFailed)
        );
    }

    fn make_parsed_common_ticket(
        common_key_id: u8,
        signature_prefix: [u8; 8],
        rights_id_generation: u8,
    ) -> Vec<u8> {
        use crate::ticket::{TicketSignatureType, TICKET_BODY_SIZE};

        let signature_type = TicketSignatureType::Rsa2048Sha256;
        let body_offset = signature_type.envelope_size();
        let mut bytes = vec![0u8; body_offset + TICKET_BODY_SIZE];
        bytes[..4].copy_from_slice(&signature_type.raw_value().to_le_bytes());
        bytes[4..12].copy_from_slice(&signature_prefix);
        let body = &mut bytes[body_offset..];
        body[0x140] = crate::ticket::TICKET_FORMAT_VERSION;
        body[0x141] = TicketTitleKeyType::Aes128Cbc.raw_value();
        body[0x145] = common_key_id;
        body[0x160..0x170].fill(0x11);
        body[0x16f] = rights_id_generation;
        bytes
    }

    #[test]
    fn fake_signed_zero_common_key_id_uses_rights_id_generation() {
        let bytes = make_parsed_common_ticket(0, [0xff; 8], 0x0e);
        let ticket = crate::ticket::parse_ticket(&bytes).unwrap();
        assert_eq!(common_key_generation_from_parsed_ticket(&ticket), 0x0e);
        assert_eq!(
            master_key_revision_from_common_key_id(
                common_key_generation_from_parsed_ticket(&ticket)
            ),
            0x0d
        );
    }

    #[test]
    fn genuine_signature_or_low_rights_id_generation_keeps_ticket_common_key_id() {
        let signed = make_parsed_common_ticket(0, [0x5a; 8], 0x0e);
        let ticket = crate::ticket::parse_ticket(&signed).unwrap();
        assert_eq!(common_key_generation_from_parsed_ticket(&ticket), 0);

        let legacy_fake = make_parsed_common_ticket(0, [0xff; 8], 0x02);
        let ticket = crate::ticket::parse_ticket(&legacy_fake).unwrap();
        assert_eq!(common_key_generation_from_parsed_ticket(&ticket), 0);

        let explicit_generation = make_parsed_common_ticket(0x0f, [0xff; 8], 0x0e);
        let ticket = crate::ticket::parse_ticket(&explicit_generation).unwrap();
        assert_eq!(common_key_generation_from_parsed_ticket(&ticket), 0x0f);
    }

    #[test]
    fn fake_signed_ticket_decrypts_with_rights_id_generation_minus_one_titlekek() {
        use aes::{
            cipher::{Array, BlockCipherEncrypt, KeyInit},
            Aes128,
        };

        let title_key_revision_0d = [0x0du8; 16];
        let wrong_adjacent_revision_0e = [0x0eu8; 16];
        let expected_title_key = [0x42u8; 16];

        // Build an encrypted common title key using titlekek_0d. Supplying a
        // deliberately different titlekek_0e ensures this exercises the
        // generation-to-revision conversion, not just the parser helper.
        let mut key_array = Array::from(title_key_revision_0d);
        let cipher = Aes128::new(&key_array);
        key_array.as_mut_slice().zeroize();
        let mut encrypted_title_key = Array::from(expected_title_key);
        cipher.encrypt_block(&mut encrypted_title_key);

        let mut bytes = make_parsed_common_ticket(0, [0xff; 8], 0x0e);
        let body_offset = crate::ticket::TicketSignatureType::Rsa2048Sha256.envelope_size();
        bytes[body_offset + 0x40..body_offset + 0x50]
            .copy_from_slice(encrypted_title_key.as_slice());
        encrypted_title_key.as_mut_slice().zeroize();

        let ticket = crate::ticket::parse_ticket(&bytes).unwrap();
        let encode = |key: &[u8; 16]| {
            key.iter().map(|byte| format!("{byte:02x}")).collect::<String>()
        };
        let key_file = format!(
            "ticket_commonkey_0d={}\nticket_commonkey_0e={}\n",
            encode(&title_key_revision_0d),
            encode(&wrong_adjacent_revision_0e),
        );

        let decrypted = decrypt_common_ticket_title_key_from_parsed(&ticket, key_file.as_bytes())
            .unwrap();
        assert_eq!(decrypted.as_bytes(), &expected_title_key);
    }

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
