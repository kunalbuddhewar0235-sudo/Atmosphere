//! Bounded parsing and caller-trust-key verification for Nintendo Switch tickets.
//!
//! The parser borrows the original ticket bytes and performs no heap allocation.
//! Cryptographic verification is separate from parsing: callers must validate
//! the certificate chain and then supply the selected ticket signing public key.
//! No Nintendo root or ticket certificate is embedded here.

use crate::nca::{NcaContentKey, NcaError, NcaHeader};
use rsa::{Pkcs1v15Sign, PublicKey, sha2::Sha256 as RsaSha256};
use sha2::Digest;

/// Maximum ticket size accepted by the bounded parser (16 MiB).
pub const MAX_TICKET_BYTES: usize = 16 * 1024 * 1024;

/// Fixed size of the Switch ticket body before optional section records.
pub const TICKET_FIXED_BODY_BYTES: usize = 0x180;

/// Supported Nintendo Switch ticket signature encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketSignatureType {
    /// RSA-4096 with SHA-1 (parsed; verification is not implemented).
    Rsa4096Sha1,
    /// RSA-2048 with SHA-1 (parsed; verification is not implemented).
    Rsa2048Sha1,
    /// ECDSA with SHA-1 (parsed; verification is not implemented).
    EcdsaSha1,
    /// RSA-4096 with SHA-256.
    Rsa4096Sha256,
    /// RSA-2048 with SHA-256.
    Rsa2048Sha256,
    /// ECDSA with SHA-256 (parsed; verification is not implemented).
    EcdsaSha256,
    /// HMAC-SHA1-160 (parsed; requires a separate secret-key verification path).
    HmacSha1,
}

impl TicketSignatureType {
    fn from_raw(value: u32) -> Result<Self, TicketError> {
        match value {
            0x0001_0000 => Ok(Self::Rsa4096Sha1),
            0x0001_0001 => Ok(Self::Rsa2048Sha1),
            0x0001_0002 => Ok(Self::EcdsaSha1),
            0x0001_0003 => Ok(Self::Rsa4096Sha256),
            0x0001_0004 => Ok(Self::Rsa2048Sha256),
            0x0001_0005 => Ok(Self::EcdsaSha256),
            0x0001_0006 => Ok(Self::HmacSha1),
            _ => Err(TicketError::UnsupportedSignatureType),
        }
    }

    const fn signature_len(self) -> usize {
        match self {
            Self::Rsa4096Sha1 | Self::Rsa4096Sha256 => 0x200,
            Self::Rsa2048Sha1 | Self::Rsa2048Sha256 => 0x100,
            Self::EcdsaSha1 | Self::EcdsaSha256 => 0x3c,
            Self::HmacSha1 => 0x14,
        }
    }

    const fn body_offset(self) -> usize {
        let signature_len = self.signature_len();
        let padding_len = if signature_len == 0x3c {
            0x40
        } else if signature_len == 0x14 {
            0x28
        } else {
            0x3c
        };
        4 + signature_len + padding_len
    }
}

/// How a ticket stores its title key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketTitleKeyType {
    /// A common title key encrypted with the firmware titlekek.
    Common,
    /// A console-personalized RSA-OAEP title-key block.
    Personalized,
}

/// Ticket parsing, validation, or cryptographic-verification failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketError {
    /// The ticket is shorter than its signature and fixed body fields.
    Truncated,
    /// The ticket exceeds the parser's configured input bound.
    TooLarge,
    /// The signature type is not recognized.
    UnsupportedSignatureType,
    /// The issuer field is not NUL terminated within its fixed-width field.
    InvalidIssuer,
    /// The title-key type is neither common nor personalized.
    UnsupportedTitleKeyType,
    /// Optional section-record offsets and sizes are inconsistent.
    InvalidSectionMetadata,
    /// The selected signature encoding has no verifier in this implementation.
    UnsupportedSignatureAlgorithm,
    /// The signature did not verify against the supplied RSA public key.
    SignatureVerificationFailed,
    /// The ticket Rights ID does not exactly match the NCA Rights ID.
    RightsIdMismatch,
    /// This ticket uses a personalized title-key block, not a common key.
    PersonalizedTitleKeyUnsupported,
    /// The NCA header rejected the title-key decryption request.
    NcaKeyDecryptionFailed(NcaError),
}

impl From<NcaError> for TicketError {
    fn from(value: NcaError) -> Self {
        Self::NcaKeyDecryptionFailed(value)
    }
}

/// A parsed Switch ticket borrowing its original bytes.
///
/// This type intentionally does not implement Debug: the raw ticket contains
/// encrypted title-key material and should not be dumped into logs.
pub struct Ticket<'a> {
    source: &'a [u8],
    body_offset: usize,
    signature_type: TicketSignatureType,
    title_key_type: TicketTitleKeyType,
    rights_id: [u8; 16],
}

impl<'a> Ticket<'a> {
    /// Parses a ticket without copying its contents or allocating memory.
    pub fn parse(source: &'a [u8]) -> Result<Self, TicketError> {
        if source.len() > MAX_TICKET_BYTES {
            return Err(TicketError::TooLarge);
        }
        if source.len() < 4 {
            return Err(TicketError::Truncated);
        }

        let raw_signature_type = read_u32_le(source, 0)?;
        let signature_type = TicketSignatureType::from_raw(raw_signature_type)?;
        let signature_end = 4usize
            .checked_add(signature_type.signature_len())
            .ok_or(TicketError::Truncated)?;
        let body_offset = signature_type.body_offset();
        let minimum_len = body_offset
            .checked_add(TICKET_FIXED_BODY_BYTES)
            .ok_or(TicketError::Truncated)?;
        if source.len() < minimum_len || signature_end > body_offset {
            return Err(TicketError::Truncated);
        }

        let body = source.get(body_offset..).ok_or(TicketError::Truncated)?;
        let issuer = body.get(..0x40).ok_or(TicketError::Truncated)?;
        if !issuer.contains(&0) {
            return Err(TicketError::InvalidIssuer);
        }

        let title_key_type = match *body.get(0x141).ok_or(TicketError::Truncated)? {
            0 => TicketTitleKeyType::Common,
            1 => TicketTitleKeyType::Personalized,
            _ => return Err(TicketError::UnsupportedTitleKeyType),
        };

        let rights_id: [u8; 16] = body
            .get(0x160..0x170)
            .ok_or(TicketError::Truncated)?
            .try_into()
            .map_err(|_| TicketError::Truncated)?;

        let section_total_size = read_u32_le(body, 0x174)?;
        let section_header_offset = read_u32_le(body, 0x178)?;
        let section_count = read_u16_le(body, 0x17c)?;
        let section_entry_size = read_u16_le(body, 0x17e)?;

        if section_header_offset != 0 {
            let minimum_section_offset = u32::try_from(minimum_len)
                .map_err(|_| TicketError::InvalidSectionMetadata)?;
            if section_header_offset < minimum_section_offset
                || usize::try_from(section_header_offset)
                    .map_err(|_| TicketError::InvalidSectionMetadata)?
                    > source.len()
            {
                return Err(TicketError::InvalidSectionMetadata);
            }
            let required_entries = u32::from(section_count)
                .checked_mul(u32::from(section_entry_size))
                .ok_or(TicketError::InvalidSectionMetadata)?;
            if required_entries > section_total_size {
                return Err(TicketError::InvalidSectionMetadata);
            }
            let section_end = section_header_offset
                .checked_add(section_total_size)
                .ok_or(TicketError::InvalidSectionMetadata)?;
            if usize::try_from(section_end)
                .map_err(|_| TicketError::InvalidSectionMetadata)?
                > source.len()
            {
                return Err(TicketError::InvalidSectionMetadata);
            }
            if section_count > 0 && section_entry_size == 0 {
                return Err(TicketError::InvalidSectionMetadata);
            }
        } else if section_count != 0 || section_total_size != 0 {
            return Err(TicketError::InvalidSectionMetadata);
        }

        Ok(Self {
            source,
            body_offset,
            signature_type,
            title_key_type,
            rights_id,
        })
    }

    /// Returns the signature encoding declared by this ticket.
    pub const fn signature_type(&self) -> TicketSignatureType {
        self.signature_type
    }

    /// Returns the common or personalized title-key storage mode.
    pub const fn title_key_type(&self) -> TicketTitleKeyType {
        self.title_key_type
    }

    /// Returns the Switch ticket-format version byte.
    pub fn format_version(&self) -> u8 {
        self.source[self.body_offset + 0x140]
    }

    /// Returns the key-generation byte used to select titlekek material.
    pub fn key_generation(&self) -> u8 {
        self.source[self.body_offset + 0x145]
    }

    /// Returns the title Rights ID stored in the ticket.
    pub const fn rights_id(&self) -> &[u8; 16] {
        &self.rights_id
    }

    /// Returns the NUL-trimmed issuer field.
    pub fn issuer(&self) -> &'a [u8] {
        let field = &self.source[self.body_offset..self.body_offset + 0x40];
        let end = field.iter().position(|byte| *byte == 0).unwrap_or(field.len());
        &field[..end]
    }

    /// Returns the encrypted 0x100-byte title-key block.
    ///
    /// The returned bytes are still encrypted. Do not log them or treat them as
    /// a decrypted content key.
    pub fn encrypted_title_key_block(&self) -> &'a [u8] {
        let start = self.body_offset + 0x40;
        &self.source[start..start + 0x100]
    }

    /// Verifies RSA/SHA-256 ticket signatures with a caller-supplied RSA key.
    ///
    /// The public key must already be selected from a certificate chain whose
    /// issuer and trust path the caller has validated. This method does not
    /// establish Nintendo root-of-trust authenticity by itself.
    pub fn verify_signature(&self, trusted_ticket_key: &PublicKey) -> Result<(), TicketError> {
        if !matches!(
            self.signature_type,
            TicketSignatureType::Rsa4096Sha256 | TicketSignatureType::Rsa2048Sha256
        ) {
            return Err(TicketError::UnsupportedSignatureAlgorithm);
        }

        let signature_end = 4 + self.signature_type.signature_len();
        let signature = self
            .source
            .get(4..signature_end)
            .ok_or(TicketError::Truncated)?;
        let body = self.source.get(self.body_offset..).ok_or(TicketError::Truncated)?;
        let digest = RsaSha256::digest(body);
        trusted_ticket_key
            .verify(Pkcs1v15Sign::new::<RsaSha256>(), &digest, signature)
            .map_err(|_| TicketError::SignatureVerificationFailed)
    }

    /// Decrypts a common ticket title key only after checking its exact NCA Rights ID.
    ///
    /// The master key must correspond to this ticket's key-generation byte, and
    /// titlekek_source must be the matching firmware source. Certificate
    /// authenticity is a separate prerequisite: call verify_signature first.
    pub fn decrypt_common_title_key(
        &self,
        nca: &NcaHeader,
        master_key: &[u8; 16],
        titlekek_source: &[u8; 16],
    ) -> Result<NcaContentKey, TicketError> {
        if self.title_key_type != TicketTitleKeyType::Common {
            return Err(TicketError::PersonalizedTitleKeyUnsupported);
        }
        if self.rights_id != nca.rights_id {
            return Err(TicketError::RightsIdMismatch);
        }

        let title_key_block = self.encrypted_title_key_block();
        let encrypted_title_key: &[u8; 16] = title_key_block
            .get(..16)
            .ok_or(TicketError::Truncated)?
            .try_into()
            .map_err(|_| TicketError::Truncated)?;

        nca.decrypt_rights_id_title_key(master_key, titlekek_source, encrypted_title_key)
            .map_err(TicketError::from)
    }
}

fn read_u16_le(source: &[u8], offset: usize) -> Result<u16, TicketError> {
    let end = offset.checked_add(2).ok_or(TicketError::Truncated)?;
    let bytes = source.get(offset..end).ok_or(TicketError::Truncated)?;
    let raw: [u8; 2] = bytes.try_into().map_err(|_| TicketError::Truncated)?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32_le(source: &[u8], offset: usize) -> Result<u32, TicketError> {
    let end = offset.checked_add(4).ok_or(TicketError::Truncated)?;
    let bytes = source.get(offset..end).ok_or(TicketError::Truncated)?;
    let raw: [u8; 4] = bytes.try_into().map_err(|_| TicketError::Truncated)?;
    Ok(u32::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const TEST_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAvcbft5d2nyPd0MRp+Q8V
WU4Kz0vz7W10w9/wFIAx8ohfJkVIzCRv0rF+HCqcVZM4sJ+JfATcapoc3qZXiUkQ
76Cf+Xl6v8sDAGPnwuv6bXwTlzEMfhNFd4twsTiYue/MhR7yiinOqIND1UN4ZaNV
eRq6DklrqCxzgMeH4jNzjsBgSrFB9KHRTHePGRLbTir0hD4OkN+k/8h6lA/E/LyC
YlL5g8Ho7YJnW53vOAY8K29hp4IArand5wwRn055Axc2cwX1TOTM8e4S3BlRWIXW
4TDYm9K2EWVK1c//LiNM/W4TMb8S2qFaOiYDHyzM7usLmvidZzKVTPykNlA9+cdI
6QIDAQAB
-----END PUBLIC KEY-----";

    const TEST_SIGNATURE: [u8; 256] = [
        20, 117, 51, 87, 20, 38, 200, 75, 83, 145, 42, 21, 202, 200, 109, 82,
        92, 160, 133, 167, 109, 73, 76, 214, 58, 191, 245, 164, 207, 230, 200, 145,
        95, 123, 3, 92, 63, 184, 189, 111, 10, 216, 95, 171, 229, 123, 51, 61,
        222, 40, 134, 64, 155, 131, 244, 130, 75, 43, 126, 17, 68, 169, 32, 207,
        159, 32, 231, 185, 27, 191, 89, 37, 253, 94, 66, 80, 176, 124, 132, 26,
        53, 254, 13, 203, 1, 227, 232, 43, 98, 15, 65, 137, 189, 50, 53, 173,
        174, 110, 123, 149, 192, 80, 76, 158, 206, 16, 245, 249, 27, 203, 150, 146,
        166, 76, 82, 180, 76, 74, 41, 53, 171, 113, 79, 90, 134, 114, 121, 127,
        204, 180, 87, 153, 226, 205, 151, 188, 81, 252, 107, 14, 0, 194, 87, 36,
        43, 181, 175, 160, 56, 75, 22, 241, 4, 49, 104, 192, 83, 177, 75, 193,
        224, 74, 57, 91, 113, 220, 153, 179, 36, 131, 91, 71, 2, 161, 154, 23,
        82, 33, 118, 240, 252, 101, 126, 225, 201, 244, 31, 160, 229, 243, 233, 157,
        245, 182, 226, 147, 57, 50, 156, 93, 201, 234, 86, 104, 8, 53, 246, 25,
        42, 78, 125, 208, 228, 80, 252, 195, 23, 101, 134, 177, 248, 132, 28, 64,
        102, 255, 255, 240, 15, 48, 171, 198, 105, 183, 33, 184, 174, 47, 180, 80,
        78, 108, 12, 64, 153, 196, 206, 172, 132, 243, 152, 63, 162, 10, 208, 34,
    ];

    fn ticket_fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x2c0];
        bytes[..4].copy_from_slice(&0x0001_0004u32.to_le_bytes());
        bytes[4..0x104].copy_from_slice(&TEST_SIGNATURE);
        let body = &mut bytes[0x140..];
        let issuer = b"Root-CA00000003-XS00000020";
        body[..issuer.len()].copy_from_slice(issuer);
        body[issuer.len()] = 0;
        body[0x40..0x50].copy_from_slice(&[
            0x72, 0x21, 0x39, 0x39, 0x18, 0xa2, 0x4d, 0x7d,
            0x0e, 0xe3, 0xf2, 0x22, 0x3b, 0xfa, 0x5b, 0x35,
        ]);
        body[0x140] = 2;
        body[0x141] = 0;
        body[0x142..0x144].copy_from_slice(&0u16.to_le_bytes());
        body[0x144] = 0;
        body[0x145] = 0;
        body[0x146..0x14a].copy_from_slice(&0u32.to_le_bytes());
        body[0x150..0x158].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        body[0x158..0x160].copy_from_slice(&0u64.to_le_bytes());
        body[0x160..0x170].copy_from_slice(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
        ]);
        body[0x170..0x174].copy_from_slice(&0u32.to_le_bytes());
        body[0x174..0x178].copy_from_slice(&0u32.to_le_bytes());
        body[0x178..0x17c].copy_from_slice(&0x2c0u32.to_le_bytes());
        body[0x17c..0x17e].copy_from_slice(&0u16.to_le_bytes());
        body[0x17e..0x180].copy_from_slice(&0u16.to_le_bytes());
        bytes
    }

    fn nca_fixture(rights_id: [u8; 16]) -> NcaHeader {
        let mut bytes = vec![0u8; 0xc00];
        bytes[0x200..0x204].copy_from_slice(b"NCA3");
        bytes[0x204] = 0;
        bytes[0x205] = 0;
        bytes[0x208..0x210].copy_from_slice(&0x2000u64.to_le_bytes());
        bytes[0x230..0x240].copy_from_slice(&rights_id);
        bytes[0x240..0x244].copy_from_slice(&8u32.to_le_bytes());
        bytes[0x244..0x248].copy_from_slice(&16u32.to_le_bytes());
        let fs_start = 0x400;
        bytes[fs_start..fs_start + 2].copy_from_slice(&2u16.to_le_bytes());
        bytes[fs_start + 2] = 1;
        bytes[fs_start + 3] = 2;
        bytes[fs_start + 4] = 3;
        let digest: [u8; 32] = Sha256::digest(&bytes[fs_start..fs_start + 0x200]).into();
        bytes[0x280..0x2a0].copy_from_slice(&digest);
        match NcaHeader::parse_decrypted(0x2000, &bytes) {
            Ok(header) => header,
            Err(error) => panic!("NCA fixture was rejected: {error:?}"),
        }
    }

    #[test]
    fn parses_and_verifies_common_rsa_sha256_ticket() {
        use rsa::pkcs8::DecodePublicKey;

        let bytes = ticket_fixture();
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("valid ticket fixture failed to parse: {error:?}"),
        };
        let public_key = match PublicKey::from_public_key_pem(TEST_PUBLIC_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("test public key failed to parse: {error:?}"),
        };

        assert_eq!(ticket.signature_type(), TicketSignatureType::Rsa2048Sha256);
        assert_eq!(ticket.title_key_type(), TicketTitleKeyType::Common);
        assert_eq!(ticket.format_version(), 2);
        assert_eq!(ticket.key_generation(), 0);
        assert_eq!(ticket.issuer(), b"Root-CA00000003-XS00000020");
        assert!(ticket.verify_signature(&public_key).is_ok());
    }

    #[test]
    fn common_title_key_decryption_requires_an_exact_rights_id_match() {
        let bytes = ticket_fixture();
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("valid ticket fixture failed to parse: {error:?}"),
        };
        let matching_nca = nca_fixture(*ticket.rights_id());
        let master_key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6,
            0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf, 0x4f, 0x3c,
        ];
        let titlekek_source = [
            0x8d, 0xf4, 0xe9, 0xaa, 0xc5, 0xc7, 0x57, 0x3a,
            0x27, 0xd8, 0xd0, 0x55, 0xd6, 0xe4, 0xd6, 0x4b,
        ];

        let key = match ticket.decrypt_common_title_key(
            &matching_nca,
            &master_key,
            &titlekek_source,
        ) {
            Ok(key) => key,
            Err(error) => panic!("matching ticket title key failed: {error:?}"),
        };
        assert_eq!(
            key.as_bytes(),
            &[
                0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88,
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
            ]
        );

        let mismatching_nca = nca_fixture([0x99; 16]);
        assert_eq!(
            ticket.decrypt_common_title_key(
                &mismatching_nca,
                &master_key,
                &titlekek_source,
            ).err(),
            Some(TicketError::RightsIdMismatch)
        );
    }

    #[test]
    fn modified_ticket_body_fails_signature_verification() {
        use rsa::pkcs8::DecodePublicKey;

        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x170] ^= 1;
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("mutated ticket should remain structurally valid: {error:?}"),
        };
        let public_key = match PublicKey::from_public_key_pem(TEST_PUBLIC_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("test public key failed to parse: {error:?}"),
        };
        assert_eq!(
            ticket.verify_signature(&public_key),
            Err(TicketError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn rejects_unknown_signature_and_bad_section_ranges() {
        let mut bytes = ticket_fixture();
        bytes[..4].copy_from_slice(&0xfeed_beefu32.to_le_bytes());
        assert_eq!(
            Ticket::parse(&bytes).err(),
            Some(TicketError::UnsupportedSignatureType)
        );

        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x178..0x140 + 0x17c]
            .copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            Ticket::parse(&bytes).err(),
            Some(TicketError::InvalidSectionMetadata)
        );
    }

    #[test]
    fn personalized_title_key_path_fails_closed() {
        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x141] = 1;
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("personalized ticket structure was rejected: {error:?}"),
        };
        let nca = nca_fixture(*ticket.rights_id());
        assert_eq!(
            ticket.decrypt_common_title_key(&nca, &[0x11; 16], &[0x22; 16]).err(),
            Some(TicketError::PersonalizedTitleKeyUnsupported)
        );
    }

    #[test]
    fn rejects_truncated_ticket() {
        assert_eq!(Ticket::parse(&[0u8; 3]).err(), Some(TicketError::Truncated));
    }
}
