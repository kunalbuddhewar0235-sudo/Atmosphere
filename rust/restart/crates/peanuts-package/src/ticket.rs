//! Bounded parsing and caller-trust-key verification for Nintendo Switch tickets.
//!
//! The parser borrows the original ticket bytes and performs no heap allocation.
//! Cryptographic verification is separate from parsing: callers must validate
//! the certificate chain and then supply the selected ticket signing public key.
//! No Nintendo root or ticket certificate is embedded here.

use crate::certificate::{EsCertificateChain, EsCertificateError, EsRootTrustAnchor, EsTicketSigningKey};
use purecrypto::ec::binary::{BinaryCurveId, BinaryPublicKey, BinarySignature};
use purecrypto::hash::{Sha1 as PureSha1, Sha256 as PureSha256};
use crate::nca::{NcaContentKey, NcaError, NcaHeader};
use hmac::{Hmac, KeyInit, Mac};
use rsa::{Oaep, Pkcs1v15Sign, PrivateKey, PublicKey, sha2::{Digest as _, Sha256 as RsaSha256}, traits::PublicKeyParts};
use zeroize::Zeroize;

/// Maximum ticket size accepted by the bounded parser (16 MiB).
pub const MAX_TICKET_BYTES: usize = 16 * 1024 * 1024;
/// Maximum caller-supplied HMAC-SHA1 secret size (1 KiB).
pub const MAX_TICKET_HMAC_KEY_BYTES: usize = 1024;

/// Fixed signed data-area size for a Switch ES ticket (including opaque trailing bytes).
pub const TICKET_FIXED_BODY_BYTES: usize = 0x2c0;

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
    /// A console-personalized RSA-2048 OAEP/SHA-256 title-key block requiring the device key.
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
    /// The ticket format version is not the Switch ES ticket version 2.
    UnsupportedTicketVersion,
    /// The title-key type is neither common nor personalized.
    UnsupportedTitleKeyType,
    /// The ticket's master-key revision exceeds the supported keyset range.
    UnsupportedMasterKeyRevision,
    /// The supplied master-key revision does not match the ticket's revision.
    KeyGenerationMismatch { ticket: u8, supplied: u8 },
    /// The selected signature encoding has no verifier in this implementation.
    UnsupportedSignatureAlgorithm,
    /// The signature did not verify against the supplied RSA public key.
    SignatureVerificationFailed,
    /// The ticket Rights ID does not exactly match the NCA Rights ID.
    RightsIdMismatch,
    /// This ticket uses a personalized title-key block, not a common key.
    PersonalizedTitleKeyUnsupported,
    /// The certificate chain did not validate to the selected ES Root key.
    CertificateChainVerificationFailed(EsCertificateError),
    /// The caller supplied an empty or over-limit HMAC secret.
    InvalidHmacKey,
    /// The personalized ticket private key is not a valid RSA-2048 key.
    InvalidPersonalizedRsaKey,
    /// The personalized title-key block failed RSA-OAEP/SHA-256 decryption.
    PersonalizedTitleKeyDecryptionFailed,
    /// The decrypted personalized title-key message was not exactly 16 bytes.
    InvalidPersonalizedTitleKeyLength,
    /// The NCA header rejected the title-key decryption request.
    NcaKeyDecryptionFailed(NcaError),
}

impl From<NcaError> for TicketError {
    fn from(value: NcaError) -> Self {
        Self::NcaKeyDecryptionFailed(value)
    }
}

/// Caller-supplied master-key material for decrypting a common ticket title key.
///
/// The revision is the ticket's explicit master-key revision (0..=31), not the
/// generation encoding used by NCA headers. Key bytes are zeroized on drop.
pub struct TicketCommonKeyMaterial {
    master_key_revision: u8,
    master_key: [u8; 16],
    titlekek_source: [u8; 16],
}

impl TicketCommonKeyMaterial {
    /// Creates key material for one explicitly selected firmware revision.
    pub fn new(
        master_key_revision: u8,
        master_key: [u8; 16],
        titlekek_source: [u8; 16],
    ) -> Result<Self, TicketError> {
        let mut master_key = master_key;
        let mut titlekek_source = titlekek_source;
        if master_key_revision > 0x1f {
            master_key.zeroize();
            titlekek_source.zeroize();
            return Err(TicketError::UnsupportedMasterKeyRevision);
        }
        Ok(Self {
            master_key_revision,
            master_key,
            titlekek_source,
        })
    }

    /// Returns the selected master-key revision without exposing key bytes.
    pub const fn master_key_revision(&self) -> u8 {
        self.master_key_revision
    }
}

impl Drop for TicketCommonKeyMaterial {
    fn drop(&mut self) {
        self.master_key.zeroize();
        self.titlekek_source.zeroize();
    }
}

/// A caller-supplied HMAC-SHA1 secret for the legacy ticket signature type.
///
/// The secret is bounded, never formatted for debugging, and zeroized on drop.
/// A real HMAC key must come from the caller's trusted platform/key source.
pub struct TicketHmacKey {
    key: Vec<u8>,
}

impl TicketHmacKey {
    /// Creates an HMAC key from 1 to 1024 bytes.
    pub fn new(secret: &[u8]) -> Result<Self, TicketError> {
        if secret.is_empty() || secret.len() > MAX_TICKET_HMAC_KEY_BYTES {
            return Err(TicketError::InvalidHmacKey);
        }
        let mut key = Vec::new();
        key.try_reserve_exact(secret.len())
            .map_err(|_| TicketError::InvalidHmacKey)?;
        key.extend_from_slice(secret);
        Ok(Self { key })
    }
}

impl Drop for TicketHmacKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// A console-specific RSA-2048 private key for personalized tickets.
///
/// The key must be supplied by the caller from the target console's own
/// eTicket key material. It is not derivable from retail/development firmware
/// trust anchors. The RSA crate zeroizes private components when dropped.
pub struct TicketPersonalizedKey {
    private_key: PrivateKey,
}

impl TicketPersonalizedKey {
    /// Creates a personalized-ticket key from a validated RSA-2048 private key.
    pub fn new(private_key: PrivateKey) -> Result<Self, TicketError> {
        if private_key.size() != 0x100 || private_key.validate().is_err() {
            return Err(TicketError::InvalidPersonalizedRsaKey);
        }
        Ok(Self { private_key })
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

        let signature_header: [u8; 4] = source
            .get(..4)
            .ok_or(TicketError::Truncated)?
            .try_into()
            .map_err(|_| TicketError::Truncated)?;
        let raw_signature_type_be = u32::from_be_bytes(signature_header);
        let raw_signature_type_le = u32::from_le_bytes(signature_header);
        let signature_type = match TicketSignatureType::from_raw(raw_signature_type_be) {
            Ok(signature_type) => signature_type,
            Err(_) => TicketSignatureType::from_raw(raw_signature_type_le)?,
        };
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

        let ticket_format_version = *body.get(0x140).ok_or(TicketError::Truncated)?;
        if ticket_format_version != 2 {
            return Err(TicketError::UnsupportedTicketVersion);
        }
        let master_key_revision = *body.get(0x145).ok_or(TicketError::Truncated)?;
        if master_key_revision > 0x1f {
            return Err(TicketError::UnsupportedMasterKeyRevision);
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

    /// Returns the ticket's explicit master-key revision (0..=31).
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
        let signature_end = 4 + self.signature_type.signature_len();
        let signature = self
            .source
            .get(4..signature_end)
            .ok_or(TicketError::Truncated)?;
        let body_end = self
            .body_offset
            .checked_add(TICKET_FIXED_BODY_BYTES)
            .ok_or(TicketError::Truncated)?;
        let body = self
            .source
            .get(self.body_offset..body_end)
            .ok_or(TicketError::Truncated)?;

        let verification = match self.signature_type {
            TicketSignatureType::Rsa4096Sha1 | TicketSignatureType::Rsa2048Sha1 => {
                let digest = sha1::Sha1::digest(body);
                trusted_ticket_key.verify(
                    Pkcs1v15Sign::new::<sha1::Sha1>(),
                    &digest,
                    signature,
                )
            }
            TicketSignatureType::Rsa4096Sha256 | TicketSignatureType::Rsa2048Sha256 => {
                let digest = RsaSha256::digest(body);
                trusted_ticket_key.verify(
                    Pkcs1v15Sign::new::<RsaSha256>(),
                    &digest,
                    signature,
                )
            }
            _ => return Err(TicketError::UnsupportedSignatureAlgorithm),
        };
        verification.map_err(|_| TicketError::SignatureVerificationFailed)
    }

    /// Verifies this ticket using an ES certificate chain anchored by a caller-supplied Root key.
    ///
    /// The chain is validated first, then the exact issuer identity in the ticket
    /// is resolved to its certificate public key. No trust anchor is embedded.
    pub fn verify_signature_with_certificate_chain(
        &self,
        certificate_chain: &EsCertificateChain<'_>,
        root_public_key: &PublicKey,
    ) -> Result<(), TicketError> {
        certificate_chain
            .verify(root_public_key)
            .map_err(TicketError::CertificateChainVerificationFailed)?;
        let signing_key = certificate_chain
            .ticket_verification_key(self.issuer())
            .map_err(TicketError::CertificateChainVerificationFailed)?;
        match signing_key {
            EsTicketSigningKey::Rsa(key) => self.verify_signature(key),
            EsTicketSigningKey::Ecdsa233(key) => self.verify_ecdsa_signature(key),
        }
    }

    /// Verifies an RSA ticket through a validated certificate chain and explicit ES Root.
    ///
    /// This is the preferred entry point when using the built-in retail/development
    /// trust anchors or a caller-supplied firmware Root modulus.
    pub fn verify_signature_with_root_anchor(
        &self,
        certificate_chain: &EsCertificateChain<'_>,
        root_trust_anchor: &EsRootTrustAnchor,
    ) -> Result<(), TicketError> {
        certificate_chain
            .verify_with_trust_anchor(root_trust_anchor)
            .map_err(TicketError::CertificateChainVerificationFailed)?;
        let signing_key = certificate_chain
            .ticket_verification_key(self.issuer())
            .map_err(TicketError::CertificateChainVerificationFailed)?;
        match signing_key {
            EsTicketSigningKey::Rsa(key) => self.verify_signature(key),
            EsTicketSigningKey::Ecdsa233(key) => self.verify_ecdsa_signature(key),
        }
    }

    /// Verifies ECDSA-233/SHA-1 or ECDSA-233/SHA-256 ticket signatures.
    ///
    /// The key must be obtained from an ES certificate chain that has already
    /// been validated against the selected Root trust anchor.
    pub fn verify_ecdsa_signature(
        &self,
        trusted_ticket_key: &BinaryPublicKey,
    ) -> Result<(), TicketError> {
        let signature_end = 4usize
            .checked_add(self.signature_type.signature_len())
            .ok_or(TicketError::Truncated)?;
        let signature = self
            .source
            .get(4..signature_end)
            .ok_or(TicketError::Truncated)?;
        let body_end = self
            .body_offset
            .checked_add(TICKET_FIXED_BODY_BYTES)
            .ok_or(TicketError::Truncated)?;
        let body = self
            .source
            .get(self.body_offset..body_end)
            .ok_or(TicketError::Truncated)?;
        let parsed_signature = BinarySignature::from_bytes(BinaryCurveId::Sect233r1, signature)
            .map_err(|_| TicketError::SignatureVerificationFailed)?;

        match self.signature_type {
            TicketSignatureType::EcdsaSha1 => trusted_ticket_key
                .verify::<PureSha1>(body, &parsed_signature)
                .map_err(|_| TicketError::SignatureVerificationFailed),
            TicketSignatureType::EcdsaSha256 => trusted_ticket_key
                .verify::<PureSha256>(body, &parsed_signature)
                .map_err(|_| TicketError::SignatureVerificationFailed),
            _ => Err(TicketError::UnsupportedSignatureAlgorithm),
        }
    }

    /// Verifies an HMAC-SHA1-160 ticket signature using a caller-supplied secret.
    ///
    /// HMAC signatures are not certificate-authenticated. The key must be
    /// obtained from a trusted source appropriate to the platform and ticket.
    pub fn verify_hmac_signature(
        &self,
        hmac_key: &TicketHmacKey,
    ) -> Result<(), TicketError> {
        if self.signature_type != TicketSignatureType::HmacSha1 {
            return Err(TicketError::UnsupportedSignatureAlgorithm);
        }
        let signature_end = 4usize
            .checked_add(self.signature_type.signature_len())
            .ok_or(TicketError::Truncated)?;
        let signature = self
            .source
            .get(4..signature_end)
            .ok_or(TicketError::Truncated)?;
        let body_end = self
            .body_offset
            .checked_add(TICKET_FIXED_BODY_BYTES)
            .ok_or(TicketError::Truncated)?;
        let body = self
            .source
            .get(self.body_offset..body_end)
            .ok_or(TicketError::Truncated)?;

        let mut mac = Hmac::<sha1::Sha1>::new_from_slice(&hmac_key.key)
            .map_err(|_| TicketError::InvalidHmacKey)?;
        mac.update(body);
        mac.verify_slice(signature)
            .map_err(|_| TicketError::SignatureVerificationFailed)
    }

    /// Decrypts a personalized RSA-2048/OAEP-SHA-256 title key for this ticket's NCA.
    ///
    /// OAEP uses SHA-256 for both the message digest and MGF1, with an empty
    /// label. The decrypted OAEP message must be exactly 16 bytes; short or
    /// padded/ambiguous results are rejected. The ticket Rights ID is checked
    /// before private-key work begins.
    pub fn decrypt_personalized_title_key(
        &self,
        nca: &NcaHeader,
        key_material: &TicketPersonalizedKey,
    ) -> Result<NcaContentKey, TicketError> {
        if self.title_key_type != TicketTitleKeyType::Personalized {
            return Err(TicketError::PersonalizedTitleKeyUnsupported);
        }
        if self.rights_id != nca.rights_id {
            return Err(TicketError::RightsIdMismatch);
        }

        let ciphertext: &[u8; 0x100] = self
            .encrypted_title_key_block()
            .try_into()
            .map_err(|_| TicketError::Truncated)?;
        let mut plaintext = key_material
            .private_key
            .decrypt(Oaep::<rsa::sha2::Sha256>::new(), ciphertext)
            .map_err(|_| TicketError::PersonalizedTitleKeyDecryptionFailed)?;

        if plaintext.len() != 16 {
            plaintext.zeroize();
            return Err(TicketError::InvalidPersonalizedTitleKeyLength);
        }

        let mut title_key = [0u8; 16];
        title_key.copy_from_slice(&plaintext);
        plaintext.zeroize();

        let content_key = NcaContentKey::from_decrypted_key(title_key);
        title_key.zeroize();
        Ok(content_key)
    }

    /// Decrypts a common ticket title key after checking both the NCA Rights ID
    /// and the ticket's explicit master-key revision.
    ///
    /// Certificate authenticity is separate: verify the certificate chain and
    /// call verify_signature before using this result for title execution.
    pub fn decrypt_common_title_key(
        &self,
        nca: &NcaHeader,
        key_material: &TicketCommonKeyMaterial,
    ) -> Result<NcaContentKey, TicketError> {
        if self.title_key_type != TicketTitleKeyType::Common {
            return Err(TicketError::PersonalizedTitleKeyUnsupported);
        }
        if self.rights_id != nca.rights_id {
            return Err(TicketError::RightsIdMismatch);
        }
        if self.key_generation() != key_material.master_key_revision {
            return Err(TicketError::KeyGenerationMismatch {
                ticket: self.key_generation(),
                supplied: key_material.master_key_revision,
            });
        }

        let title_key_block = self.encrypted_title_key_block();
        let encrypted_title_key: &[u8; 16] = title_key_block
            .get(..16)
            .ok_or(TicketError::Truncated)?
            .try_into()
            .map_err(|_| TicketError::Truncated)?;

        nca.decrypt_rights_id_title_key(
            &key_material.master_key,
            &key_material.titlekek_source,
            encrypted_title_key,
        )
        .map_err(TicketError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const TEST_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAvEUmfphMmTgLlM3Wl6J9
iT03ot+yyubwoWSVSn+1heNk7/C+FEvMvzCQEitt1Bi1EA1Ybu4rJXzggglyViSX
iWnP8Xk/JtMbWt9b5/vGU+SjoxxJ9ZOiutXJlCZyHAokDHMZlX3wXyZVQmsWBgGM
QWsor+pnOkbf/3BwtUrG30AKkyfaCA1in1kwAbzu2kULsuDgAITR4F5B5IrwwHZN
/g837omtqDXN8AFXJzMMnwjsa9h03guOc078zLdJCjx5IPQk1yL1Fcq7XNxXEr0j
e7YfZmJSSLKiqmGH9iAOQwCM9kf6kPauAGjbNp8uhLoyvceidDAPhgJJDlhPZO10
bwIDAQAB
-----END PUBLIC KEY-----";

    const TEST_SIGNATURE: [u8; 256] = [
    102, 224, 44, 94, 96, 214, 15, 175, 161, 74, 18, 45, 128, 129, 164, 48,
    132, 52, 131, 240, 155, 209, 154, 50, 193, 107, 37, 48, 154, 18, 205, 77,
    17, 57, 190, 226, 117, 158, 183, 156, 184, 63, 137, 2, 91, 8, 0, 115,
    142, 19, 217, 244, 235, 97, 113, 87, 38, 245, 22, 197, 217, 186, 232, 40,
    80, 235, 18, 54, 22, 35, 56, 9, 127, 152, 38, 193, 222, 199, 244, 220,
    111, 104, 154, 18, 208, 69, 51, 60, 151, 200, 107, 20, 198, 219, 27, 77,
    90, 112, 162, 94, 243, 142, 192, 163, 74, 200, 23, 51, 238, 63, 198, 156,
    147, 30, 15, 27, 49, 229, 213, 137, 212, 39, 141, 254, 83, 98, 101, 243,
    57, 122, 49, 223, 23, 219, 210, 128, 250, 129, 207, 215, 238, 215, 107, 223,
    157, 44, 214, 100, 118, 107, 111, 60, 192, 170, 21, 177, 255, 184, 191, 3,
    158, 31, 1, 179, 117, 159, 204, 141, 184, 46, 180, 69, 248, 53, 20, 252,
    54, 135, 200, 180, 110, 230, 115, 240, 102, 217, 236, 77, 126, 146, 73, 7,
    6, 11, 212, 78, 230, 143, 134, 129, 182, 244, 78, 226, 153, 163, 155, 238,
    201, 114, 73, 65, 59, 201, 135, 249, 124, 216, 231, 84, 243, 198, 214, 230,
    63, 106, 254, 20, 104, 4, 177, 111, 199, 23, 180, 138, 123, 208, 53, 157,
    111, 240, 117, 196, 54, 80, 243, 108, 92, 100, 54, 73, 167, 144, 174, 121,
    ];

    fn ticket_fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x400];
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

    const TEST_SHA1_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAjaBo4AEMhMoh6E78wBzr
cNJNSKV4j8Bo1tC7n630wK8o122SWJ0sKwKxtGCQ0EFZAlELJHTRoBirMlf2PYug
uatZiCV0kkidNSzweglJt7B/waGQ0r+ZQ/XvTf82+rWiU7ePGZCK12iKvRCv/1AN
n3NPIq5xHC10dLFNsXG2EHEN1UqPPK/4eGsQex9DmuesBSecjj69ygtUhIIxzmCQ
AHzyatOq66Lu3cSBJDdFMWAaBXKcgnrK+THj6GrSGjjgCivbg5jB3qn15oGsghRf
U1yzbJo3Dy8xSRJafEEK7ojeAhCZ7tHk9thS+W+hAWrm8BYwS3aYFi8dz2UfYkji
DwIDAQAB
-----END PUBLIC KEY-----";

    const TEST_SHA1_SIGNATURE: [u8; 256] = [
        23, 97, 136, 137, 75, 104, 205, 180, 152, 197, 60, 222, 206, 191, 133, 110,
        195, 40, 74, 46, 2, 220, 197, 109, 254, 180, 253, 91, 78, 118, 235, 135,
        62, 155, 108, 209, 122, 140, 38, 159, 204, 215, 174, 24, 251, 244, 13, 40,
        124, 212, 37, 237, 131, 211, 38, 94, 137, 189, 215, 92, 34, 170, 149, 162,
        113, 106, 231, 90, 150, 181, 66, 106, 238, 185, 198, 99, 133, 151, 201, 210,
        18, 186, 180, 82, 143, 124, 186, 27, 38, 79, 170, 126, 188, 7, 34, 210,
        118, 35, 160, 244, 15, 125, 214, 88, 10, 106, 202, 64, 173, 226, 211, 37,
        116, 222, 144, 95, 123, 247, 121, 34, 205, 153, 235, 177, 162, 120, 97, 107,
        59, 114, 12, 142, 90, 94, 136, 165, 49, 148, 41, 186, 17, 253, 41, 49,
        255, 38, 9, 57, 177, 2, 19, 9, 122, 136, 86, 16, 196, 210, 182, 161,
        0, 47, 147, 146, 253, 113, 32, 166, 160, 168, 141, 46, 203, 167, 5, 124,
        231, 67, 52, 41, 166, 139, 199, 237, 47, 60, 212, 81, 108, 66, 148, 154,
        236, 230, 26, 215, 110, 33, 45, 157, 140, 109, 215, 155, 124, 151, 225, 186,
        138, 248, 95, 70, 83, 213, 51, 192, 80, 38, 230, 14, 236, 123, 148, 187,
        79, 101, 156, 173, 112, 209, 88, 7, 241, 22, 153, 131, 33, 38, 113, 101,
        176, 120, 13, 54, 193, 166, 69, 68, 65, 239, 135, 8, 197, 87, 51, 163,
    ];

    fn legacy_sha1_ticket_fixture() -> Vec<u8> {
        let mut bytes = ticket_fixture();
        bytes[..4].copy_from_slice(&0x0001_0001u32.to_le_bytes());
        bytes[4..0x104].copy_from_slice(&TEST_SHA1_SIGNATURE);
        bytes
    }

    #[test]
    fn verifies_legacy_rsa_sha1_ticket_signature() {
        use rsa::pkcs8::DecodePublicKey;

        let bytes = legacy_sha1_ticket_fixture();
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("valid legacy ticket fixture failed to parse: {error:?}"),
        };
        let public_key = match PublicKey::from_public_key_pem(TEST_SHA1_PUBLIC_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("legacy test public key failed to parse: {error:?}"),
        };

        assert_eq!(ticket.signature_type(), TicketSignatureType::Rsa2048Sha1);
        assert!(ticket.verify_signature(&public_key).is_ok());

        let mut altered = legacy_sha1_ticket_fixture();
        altered[0x140 + 0x170] ^= 1;
        let altered_ticket = match Ticket::parse(&altered) {
            Ok(ticket) => ticket,
            Err(error) => panic!("altered legacy ticket was structurally rejected: {error:?}"),
        };
        assert_eq!(
            altered_ticket.verify_signature(&public_key),
            Err(TicketError::SignatureVerificationFailed)
        );
    }

    fn make_ecdsa_es_certificate_chain(
        root_private_key: &rsa::PrivateKey,
        ticket_private_key: &purecrypto::ec::binary::BinaryPrivateKey,
    ) -> Vec<u8> {
        use rsa::{Pkcs1v15Sign, sha2::{Digest as _, Sha256}};
        let public_key = ticket_private_key.public_key();
        let sec1 = public_key.to_sec1(false);
        assert_eq!(sec1.len(), 0x3d);

        let mut body = vec![0u8; 0x100];
        let issuer = b"Root";
        body[..issuer.len()].copy_from_slice(issuer);
        body[0x40..0x44].copy_from_slice(&2u32.to_be_bytes());
        let subject = b"XS00000020";
        body[0x44..0x44 + subject.len()].copy_from_slice(subject);
        body[0x84..0x88].copy_from_slice(&1u32.to_be_bytes());
        body[0x88..0x88 + 0x1e].copy_from_slice(&sec1[1..0x1f]);
        body[0x88 + 0x1e..0x88 + 0x3c].copy_from_slice(&sec1[0x1f..]);

        let digest = Sha256::digest(&body);
        let signature = match root_private_key.sign(
            Pkcs1v15Sign::new::<Sha256>(),
            &digest,
        ) {
            Ok(signature) => signature,
            Err(error) => panic!("test ES Root certificate signature failed: {error:?}"),
        };
        assert_eq!(signature.len(), 0x100);

        let mut chain = vec![0u8; 0x140 + body.len()];
        chain[..4].copy_from_slice(&0x0001_0004u32.to_be_bytes());
        chain[4..4 + 0x100].copy_from_slice(&signature);
        chain[0x140..].copy_from_slice(&body);
        chain
    }

    fn ecdsa_ticket_fixture(
        issuer: &[u8],
        private_key: &purecrypto::ec::binary::BinaryPrivateKey,
        signature_id: u32,
        sha1: bool,
    ) -> Vec<u8> {
        let common = ticket_fixture();
        let body_start = 0x140usize;
        let body_end = body_start + TICKET_FIXED_BODY_BYTES;
        let mut body = common[body_start..body_end].to_vec();
        body[..0x40].fill(0);
        body[..issuer.len()].copy_from_slice(issuer);

        let signature = if sha1 {
            match private_key.sign::<PureSha1>(&body) {
                Ok(signature) => signature.to_bytes(),
                Err(error) => panic!("test ECDSA/SHA-1 ticket signature failed: {error:?}"),
            }
        } else {
            match private_key.sign::<PureSha256>(&body) {
                Ok(signature) => signature.to_bytes(),
                Err(error) => panic!("test ECDSA/SHA-256 ticket signature failed: {error:?}"),
            }
        };
        assert_eq!(signature.len(), 0x3c);

        let mut ticket = vec![0u8; 0x80 + TICKET_FIXED_BODY_BYTES];
        ticket[..4].copy_from_slice(&signature_id.to_be_bytes());
        ticket[4..4 + 0x3c].copy_from_slice(&signature);
        ticket[0x80..].copy_from_slice(&body);
        ticket
    }

    #[test]
    fn verifies_root_signed_ecdsa_issuer_certificate_and_ecdsa_ticket() {
        use purecrypto::ec::binary::{BinaryCurveId, BinaryPrivateKey};
        use rsa::pkcs8::DecodePrivateKey;

        let root_private_pem =
            include_str!("../tests/fixtures/personalized_test_private.pem");
        let root_private = match rsa::PrivateKey::from_pkcs8_pem(root_private_pem) {
            Ok(key) => key,
            Err(error) => panic!("test RSA Root private key failed to parse: {error:?}"),
        };
        let root_public = root_private.to_public_key();
        let ticket_private = match BinaryPrivateKey::from_bytes(BinaryCurveId::Sect233r1, &[1]) {
            Ok(key) => key,
            Err(error) => panic!("test sect233r1 key failed to parse: {error:?}"),
        };

        let chain_bytes = make_ecdsa_es_certificate_chain(&root_private, &ticket_private);
        let chain = match EsCertificateChain::parse(&chain_bytes) {
            Ok(chain) => chain,
            Err(error) => panic!("valid ECDSA ES certificate failed to parse: {error:?}"),
        };
        assert!(chain.verify(&root_public).is_ok());
        assert!(matches!(
            chain.ticket_verification_key(b"Root-XS00000020"),
            Ok(EsTicketSigningKey::Ecdsa233(_))
        ));

        for (signature_id, sha1) in [(0x0001_0002u32, true), (0x0001_0005u32, false)] {
            let ticket_bytes = ecdsa_ticket_fixture(
                b"Root-XS00000020",
                &ticket_private,
                signature_id,
                sha1,
            );
            let ticket = match Ticket::parse(&ticket_bytes) {
                Ok(ticket) => ticket,
                Err(error) => panic!("valid ECDSA ticket failed to parse: {error:?}"),
            };
            assert!(ticket.verify_signature_with_certificate_chain(&chain, &root_public).is_ok());

            let mut altered = ticket_bytes;
            altered[0x80 + 0x170] ^= 1;
            let altered_ticket = match Ticket::parse(&altered) {
                Ok(ticket) => ticket,
                Err(error) => panic!("altered ECDSA ticket failed to parse: {error:?}"),
            };
            assert_eq!(
                altered_ticket.verify_signature_with_certificate_chain(&chain, &root_public),
                Err(TicketError::SignatureVerificationFailed)
            );
        }
    }

    #[test]
    fn verifies_ticket_through_root_anchored_out_of_order_es_chain() {
        use rsa::pkcs8::DecodePublicKey;

        let chain_bytes = include_bytes!("../tests/fixtures/es_test_certificate_chain.bin");
        let root_pem = include_str!("../tests/fixtures/es_test_root_public.pem");
        let ticket_bytes = include_bytes!("../tests/fixtures/es_test_ticket.tik");

        let root_key = match PublicKey::from_public_key_pem(root_pem) {
            Ok(key) => key,
            Err(error) => panic!("test ES Root key failed to parse: {error:?}"),
        };
        let chain = match EsCertificateChain::parse(chain_bytes) {
            Ok(chain) => chain,
            Err(error) => panic!("test ES chain failed to parse: {error:?}"),
        };
        let ticket = match Ticket::parse(ticket_bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("test signed ticket failed to parse: {error:?}"),
        };

        assert_eq!(ticket.issuer(), b"Root-CA00000003-XS00000020");
        assert!(ticket.verify_signature_with_certificate_chain(&chain, &root_key).is_ok());

        let mut altered_ticket = ticket_bytes.to_vec();
        altered_ticket[0x140 + 0x200] ^= 1;
        let altered = match Ticket::parse(&altered_ticket) {
            Ok(ticket) => ticket,
            Err(error) => panic!("altered ticket should remain structurally valid: {error:?}"),
        };
        assert_eq!(
            altered.verify_signature_with_certificate_chain(&chain, &root_key),
            Err(TicketError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn accepts_both_big_and_little_endian_ticket_signature_identifiers() {
        use rsa::pkcs8::DecodePublicKey;

        let mut bytes = ticket_fixture();
        bytes[..4].copy_from_slice(&0x0001_0004u32.to_be_bytes());
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("big-endian ticket signature identifier rejected: {error:?}"),
        };
        let public_key = match PublicKey::from_public_key_pem(TEST_PUBLIC_KEY_PEM) {
            Ok(key) => key,
            Err(error) => panic!("test ticket key failed to parse: {error:?}"),
        };
        assert_eq!(ticket.signature_type(), TicketSignatureType::Rsa2048Sha256);
        assert!(ticket.verify_signature(&public_key).is_ok());
    }

    fn hmac_ticket_fixture(secret: &[u8]) -> Vec<u8> {
        let common_ticket = ticket_fixture();
        let body_start = 0x140usize;
        let body_end = body_start + TICKET_FIXED_BODY_BYTES;
        let body = &common_ticket[body_start..body_end];

        let signature_start = 4usize;
        let signature_end = signature_start + 0x14;
        let ticket_body_start = signature_start + 0x14 + 0x28;
        let mut ticket = vec![0u8; ticket_body_start + TICKET_FIXED_BODY_BYTES];
        ticket[..4].copy_from_slice(&0x0001_0006u32.to_be_bytes());
        ticket[ticket_body_start..].copy_from_slice(body);

        let mut mac = match Hmac::<sha1::Sha1>::new_from_slice(secret) {
            Ok(mac) => mac,
            Err(error) => panic!("test HMAC key rejected: {error:?}"),
        };
        mac.update(&ticket[ticket_body_start..]);
        let signature = mac.finalize().into_bytes();
        ticket[signature_start..signature_end].copy_from_slice(&signature);
        ticket
    }

    #[test]
    fn verifies_hmac_sha1_ticket_with_caller_supplied_secret() {
        let secret = [0x5a; 32];
        let bytes = hmac_ticket_fixture(&secret);
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("valid HMAC ticket failed to parse: {error:?}"),
        };
        let key = match TicketHmacKey::new(&secret) {
            Ok(key) => key,
            Err(error) => panic!("valid HMAC key rejected: {error:?}"),
        };

        assert_eq!(ticket.signature_type(), TicketSignatureType::HmacSha1);
        assert!(ticket.verify_hmac_signature(&key).is_ok());

        let mut altered = hmac_ticket_fixture(&secret);
        altered[0x40 + 0x200] ^= 1;
        let altered_ticket = match Ticket::parse(&altered) {
            Ok(ticket) => ticket,
            Err(error) => panic!("altered HMAC ticket failed to parse: {error:?}"),
        };
        assert_eq!(
            altered_ticket.verify_hmac_signature(&key),
            Err(TicketError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn rejects_empty_or_oversized_hmac_key() {
        assert_eq!(TicketHmacKey::new(&[]).err(), Some(TicketError::InvalidHmacKey));
        assert_eq!(
            TicketHmacKey::new(&[0u8; MAX_TICKET_HMAC_KEY_BYTES + 1]).err(),
            Some(TicketError::InvalidHmacKey)
        );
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

        let key_material = match TicketCommonKeyMaterial::new(
            0,
            master_key,
            titlekek_source,
        ) {
            Ok(material) => material,
            Err(error) => panic!("valid ticket key material rejected: {error:?}"),
        };
        let key = match ticket.decrypt_common_title_key(&matching_nca, &key_material) {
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
            ticket.decrypt_common_title_key(&mismatching_nca, &key_material).err(),
            Some(TicketError::RightsIdMismatch)
        );
        let wrong_revision = match TicketCommonKeyMaterial::new(1, master_key, titlekek_source) {
            Ok(material) => material,
            Err(error) => panic!("valid alternate ticket key material rejected: {error:?}"),
        };
        assert_eq!(
            ticket.decrypt_common_title_key(&matching_nca, &wrong_revision).err(),
            Some(TicketError::KeyGenerationMismatch { ticket: 0, supplied: 1 })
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
    fn rejects_unknown_signature_and_preserves_opaque_ticket_fields() {
        let mut bytes = ticket_fixture();
        bytes[..4].copy_from_slice(&0xfeed_beefu32.to_le_bytes());
        assert_eq!(
            Ticket::parse(&bytes).err(),
            Some(TicketError::UnsupportedSignatureType)
        );

        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x174..0x140 + 0x180].fill(0xff);
        assert!(Ticket::parse(&bytes).is_ok());
    }

    fn decode_hex_bytes(value: &str) -> Vec<u8> {
        let value = value.trim();
        let bytes = value.as_bytes();
        if bytes.len() % 2 != 0 {
            panic!("fixture hex has an odd number of characters");
        }
        let mut decoded = Vec::new();
        if decoded.try_reserve_exact(bytes.len() / 2).is_err() {
            panic!("fixture hex allocation failed");
        }
        let (pairs, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            panic!("fixture hex has an incomplete byte");
        }
        for pair in pairs {
            let high = match hex_digit(pair[0]) {
                Some(value) => value,
                None => panic!("fixture hex contains an invalid digit"),
            };
            let low = match hex_digit(pair[1]) {
                Some(value) => value,
                None => panic!("fixture hex contains an invalid digit"),
            };
            decoded.push((high << 4) | low);
        }
        decoded
    }

    fn hex_digit(value: u8) -> Option<u8> {
        match value {
            b'0'..=b'9' => Some(value - b'0'),
            b'a'..=b'f' => Some(value - b'a' + 10),
            b'A'..=b'F' => Some(value - b'A' + 10),
            _ => None,
        }
    }

    fn personalized_ticket_fixture(ciphertext: &[u8]) -> Vec<u8> {
        assert_eq!(ciphertext.len(), 0x100);
        let mut bytes = ticket_fixture();
        let body_start = 0x140usize;
        let title_key_start = body_start + 0x40;
        bytes[title_key_start..title_key_start + 0x100].copy_from_slice(ciphertext);
        bytes[body_start + 0x141] = 1;
        bytes
    }

    #[test]
    fn decrypts_personalized_ticket_title_key_with_console_rsa_key() {
        use rsa::pkcs8::DecodePrivateKey;

        let private_pem =
            include_str!("../tests/fixtures/personalized_test_private.pem");
        let private_key = match PrivateKey::from_pkcs8_pem(private_pem) {
            Ok(key) => key,
            Err(error) => panic!("personalized test RSA key failed to parse: {error:?}"),
        };
        let key_material = match TicketPersonalizedKey::new(private_key) {
            Ok(key) => key,
            Err(error) => panic!("valid personalized RSA-2048 key was rejected: {error:?}"),
        };
        let ciphertext = decode_hex_bytes(include_str!(
            "../tests/fixtures/personalized_test_ciphertext.hex"
        ));
        let bytes = personalized_ticket_fixture(&ciphertext);
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("personalized ticket failed to parse: {error:?}"),
        };
        let nca = nca_fixture(*ticket.rights_id());

        let title_key = match ticket.decrypt_personalized_title_key(&nca, &key_material) {
            Ok(key) => key,
            Err(error) => panic!("personalized title-key decryption failed: {error:?}"),
        };
        assert_eq!(
            title_key.as_bytes(),
            &[
                0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88,
                0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
            ]
        );
    }

    #[test]
    fn rejects_empty_oaep_message_in_personalized_ticket() {
        use rsa::pkcs8::DecodePrivateKey;

        let private_pem =
            include_str!("../tests/fixtures/personalized_test_private.pem");
        let private_key = match PrivateKey::from_pkcs8_pem(private_pem) {
            Ok(key) => key,
            Err(error) => panic!("personalized test RSA key failed to parse: {error:?}"),
        };
        let key_material = match TicketPersonalizedKey::new(private_key) {
            Ok(key) => key,
            Err(error) => panic!("valid personalized RSA-2048 key was rejected: {error:?}"),
        };
        let ciphertext = decode_hex_bytes(include_str!(
            "../tests/fixtures/personalized_empty_ciphertext.hex"
        ));
        let bytes = personalized_ticket_fixture(&ciphertext);
        let ticket = match Ticket::parse(&bytes) {
            Ok(ticket) => ticket,
            Err(error) => panic!("empty-message personalized ticket failed to parse: {error:?}"),
        };
        let nca = nca_fixture(*ticket.rights_id());

        assert_eq!(
            ticket.decrypt_personalized_title_key(&nca, &key_material).err(),
            Some(TicketError::InvalidPersonalizedTitleKeyLength)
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
        let material = match TicketCommonKeyMaterial::new(0, [0x11; 16], [0x22; 16]) {
            Ok(material) => material,
            Err(error) => panic!("valid test key material rejected: {error:?}"),
        };
        assert_eq!(
            ticket.decrypt_common_title_key(&nca, &material).err(),
            Some(TicketError::PersonalizedTitleKeyUnsupported)
        );
    }

    #[test]
    fn rejects_non_switch_ticket_version_and_out_of_range_key_revision() {
        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x140] = 1;
        assert_eq!(Ticket::parse(&bytes).err(), Some(TicketError::UnsupportedTicketVersion));

        let mut bytes = ticket_fixture();
        bytes[0x140 + 0x145] = 0x20;
        assert_eq!(Ticket::parse(&bytes).err(), Some(TicketError::UnsupportedMasterKeyRevision));
    }

    #[test]
    fn rejects_truncated_ticket() {
        assert_eq!(Ticket::parse(&[0u8; 3]).err(), Some(TicketError::Truncated));
    }
}
