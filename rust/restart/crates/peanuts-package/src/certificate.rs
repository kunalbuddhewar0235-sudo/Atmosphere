//! Bounded Nintendo Switch ES certificate parsing and Root-anchored chain validation.
//!
//! Certificate records are stored as SignatureBlock || CertificateBody. This
//! parser retains signed bodies as borrowed slices and bounds the chain length.
//! The Root public key is supplied by the caller; no console trust anchor is
//! embedded in this crate.

use rsa::{BoxedUint, Pkcs1v15Sign, PublicKey, sha2::{Digest as _, Sha256}};
use sha1::Sha1;

/// Maximum serialized ES certificate-chain size accepted by the parser.
pub const MAX_ES_CERTIFICATE_CHAIN_BYTES: usize = 1024 * 1024;
/// Maximum certificates accepted in one serialized chain.
pub const MAX_ES_CERTIFICATES: usize = 32;

const CERTIFICATE_HEADER_BYTES: usize = 0x88;
const RSA4096_MODULUS_BYTES: usize = 0x200;
const RSA2048_MODULUS_BYTES: usize = 0x100;
const RSA_PUBLIC_EXPONENT_BYTES: usize = 4;
const RSA_CERT_PADDING_BYTES: usize = 0x34;
const ECDSA_CERT_PUBLIC_KEY_BYTES: usize = 0x78;

/// Supported ES certificate public-key types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsCertificatePublicKeyType {
    /// 4096-bit RSA public key.
    Rsa4096,
    /// 2048-bit RSA public key.
    Rsa2048,
    /// 233-bit ECDSA public key (parsing only; verification is not implemented).
    Ecdsa233,
}

/// Supported ES certificate signature encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsCertificateSignatureType {
    /// RSA-4096 PKCS#1 v1.5 with SHA-1.
    Rsa4096Sha1,
    /// RSA-2048 PKCS#1 v1.5 with SHA-1.
    Rsa2048Sha1,
    /// ECDSA-233 with SHA-1.
    Ecdsa233Sha1,
    /// RSA-4096 PKCS#1 v1.5 with SHA-256.
    Rsa4096Sha256,
    /// RSA-2048 PKCS#1 v1.5 with SHA-256.
    Rsa2048Sha256,
    /// ECDSA-233 with SHA-256.
    Ecdsa233Sha256,
}

impl EsCertificateSignatureType {
    fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0x0001_0000 => Some(Self::Rsa4096Sha1),
            0x0001_0001 => Some(Self::Rsa2048Sha1),
            0x0001_0002 => Some(Self::Ecdsa233Sha1),
            0x0001_0003 => Some(Self::Rsa4096Sha256),
            0x0001_0004 => Some(Self::Rsa2048Sha256),
            0x0001_0005 => Some(Self::Ecdsa233Sha256),
            _ => None,
        }
    }

    const fn signature_len(self) -> usize {
        match self {
            Self::Rsa4096Sha1 | Self::Rsa4096Sha256 => RSA4096_MODULUS_BYTES,
            Self::Rsa2048Sha1 | Self::Rsa2048Sha256 => RSA2048_MODULUS_BYTES,
            Self::Ecdsa233Sha1 | Self::Ecdsa233Sha256 => 0x3c,
        }
    }

    const fn padding_len(self) -> usize {
        match self {
            Self::Rsa4096Sha1
            | Self::Rsa2048Sha1
            | Self::Rsa4096Sha256
            | Self::Rsa2048Sha256 => 0x3c,
            Self::Ecdsa233Sha1 | Self::Ecdsa233Sha256 => 0x40,
        }
    }

    const fn uses_sha1(self) -> bool {
        matches!(
            self,
            Self::Rsa4096Sha1 | Self::Rsa2048Sha1 | Self::Ecdsa233Sha1
        )
    }

    const fn is_rsa(self) -> bool {
        matches!(
            self,
            Self::Rsa4096Sha1
                | Self::Rsa2048Sha1
                | Self::Rsa4096Sha256
                | Self::Rsa2048Sha256
        )
    }
}

/// ES certificate parsing or trust-validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsCertificateError {
    /// The supplied chain is empty.
    EmptyChain,
    /// The chain exceeds its configured byte limit.
    ChainTooLarge,
    /// More certificates were supplied than the configured count limit.
    TooManyCertificates,
    /// A signature block is truncated or has an unknown signature identifier.
    InvalidSignatureBlock,
    /// A certificate body is truncated or has an invalid key type.
    InvalidCertificateBody,
    /// Issuer or subject text is empty, malformed, or non-ASCII.
    InvalidCertificateName,
    /// The certificate RSA modulus or exponent is malformed.
    InvalidRsaPublicKey,
    /// The same issuer/subject certificate identity appears more than once.
    DuplicateCertificate,
    /// No supplied certificate signs this certificate and it is not Root-signed.
    MissingIssuer,
    /// A certificate signature did not verify against its issuer key.
    SignatureVerificationFailed,
    /// A signature uses ECDSA, which this verifier does not yet implement.
    UnsupportedSignatureAlgorithm,
    /// A ticket issuer did not exactly match a certificate identity.
    TicketIssuerNotFound,
    /// The ticket issuer certificate does not contain an RSA signing key.
    TicketIssuerKeyUnsupported,
    /// A bounded allocation failed.
    AllocationFailed,
}

/// Parsed ES certificate with its signed body retained as a borrowed slice.
pub struct EsCertificate<'a> {
    issuer: &'a str,
    subject: &'a str,
    identity: String,
    certificate_id: u32,
    signature_type: EsCertificateSignatureType,
    signature: &'a [u8],
    signed_body: &'a [u8],
    public_key_type: EsCertificatePublicKeyType,
    public_key: CertificatePublicKey,
}

enum CertificatePublicKey {
    Rsa4096(PublicKey),
    Rsa2048(PublicKey),
    Ecdsa233,
}

impl EsCertificate<'_> {
    /// Returns the certificate issuer identifier.
    pub fn issuer(&self) -> &str { self.issuer }

    /// Returns the certificate subject name.
    pub fn subject(&self) -> &str { self.subject }

    /// Returns the ES certificate identity (issuer-subject, at most 64 bytes).
    pub fn identity(&self) -> &str { self.identity.as_str() }

    /// Returns the numeric certificate identifier.
    pub const fn certificate_id(&self) -> u32 { self.certificate_id }

    /// Returns the declared certificate signature algorithm.
    pub const fn signature_type(&self) -> EsCertificateSignatureType { self.signature_type }

    /// Returns the certificate public-key type.
    pub const fn public_key_type(&self) -> EsCertificatePublicKeyType { self.public_key_type }
}

/// A bounded, parsed chain of Nintendo Switch ES certificates.
pub struct EsCertificateChain<'a> {
    certificates: Vec<EsCertificate<'a>>,
}

impl<'a> EsCertificateChain<'a> {
    /// Parses adjacent ES SignatureBlock || CertificateBody records.
    ///
    /// The input may contain the CA and XS certificates appended to a ticket
    /// or may be a separately stored ES certificate-chain file.
    pub fn parse(source: &'a [u8]) -> Result<Self, EsCertificateError> {
        if source.is_empty() {
            return Err(EsCertificateError::EmptyChain);
        }
        if source.len() > MAX_ES_CERTIFICATE_CHAIN_BYTES {
            return Err(EsCertificateError::ChainTooLarge);
        }

        let mut certificates = Vec::new();
        let mut cursor = 0usize;

        while cursor < source.len() {
            if certificates.len() >= MAX_ES_CERTIFICATES {
                return Err(EsCertificateError::TooManyCertificates);
            }

            let signature_header_end = cursor
                .checked_add(4)
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;
            let signature_header = source
                .get(cursor..signature_header_end)
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;
            let raw_be = u32::from_be_bytes(
                signature_header
                    .try_into()
                    .map_err(|_| EsCertificateError::InvalidSignatureBlock)?,
            );
            let raw_le = u32::from_le_bytes(
                signature_header
                    .try_into()
                    .map_err(|_| EsCertificateError::InvalidSignatureBlock)?,
            );
            let signature_type = EsCertificateSignatureType::from_raw(raw_be)
                .or_else(|| EsCertificateSignatureType::from_raw(raw_le))
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;

            let signature_start = signature_header_end;
            let signature_end = signature_start
                .checked_add(signature_type.signature_len())
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;
            let body_start = signature_end
                .checked_add(signature_type.padding_len())
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;

            let signature = source
                .get(signature_start..signature_end)
                .ok_or(EsCertificateError::InvalidSignatureBlock)?;
            let body_header_end = body_start
                .checked_add(CERTIFICATE_HEADER_BYTES)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;
            let body_header = source
                .get(body_start..body_header_end)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;

            let issuer = parse_name(&body_header[..0x40])?;
            let key_type_raw = read_u32_be(body_header, 0x40)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;
            let subject = parse_name(&body_header[0x44..0x84])?;
            let certificate_id = read_u32_be(body_header, 0x84)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;

            let (public_key_type, body_len, public_key) = match key_type_raw {
                0 => {
                    let body_len = CERTIFICATE_HEADER_BYTES
                        + RSA4096_MODULUS_BYTES
                        + RSA_PUBLIC_EXPONENT_BYTES
                        + RSA_CERT_PADDING_BYTES;
                    let body_end = body_start.checked_add(body_len)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let body = source.get(body_start..body_end)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let public_key = parse_rsa_public_key(
                        &body[CERTIFICATE_HEADER_BYTES..CERTIFICATE_HEADER_BYTES + RSA4096_MODULUS_BYTES],
                        &body[CERTIFICATE_HEADER_BYTES + RSA4096_MODULUS_BYTES
                            ..CERTIFICATE_HEADER_BYTES + RSA4096_MODULUS_BYTES + RSA_PUBLIC_EXPONENT_BYTES],
                        4096,
                    )?;
                    (
                        EsCertificatePublicKeyType::Rsa4096,
                        body_len,
                        CertificatePublicKey::Rsa4096(public_key),
                    )
                }
                1 => {
                    let body_len = CERTIFICATE_HEADER_BYTES
                        + RSA2048_MODULUS_BYTES
                        + RSA_PUBLIC_EXPONENT_BYTES
                        + RSA_CERT_PADDING_BYTES;
                    let body_end = body_start.checked_add(body_len)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let body = source.get(body_start..body_end)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let public_key = parse_rsa_public_key(
                        &body[CERTIFICATE_HEADER_BYTES..CERTIFICATE_HEADER_BYTES + RSA2048_MODULUS_BYTES],
                        &body[CERTIFICATE_HEADER_BYTES + RSA2048_MODULUS_BYTES
                            ..CERTIFICATE_HEADER_BYTES + RSA2048_MODULUS_BYTES + RSA_PUBLIC_EXPONENT_BYTES],
                        2048,
                    )?;
                    (
                        EsCertificatePublicKeyType::Rsa2048,
                        body_len,
                        CertificatePublicKey::Rsa2048(public_key),
                    )
                }
                2 => (
                    EsCertificatePublicKeyType::Ecdsa233,
                    CERTIFICATE_HEADER_BYTES + ECDSA_CERT_PUBLIC_KEY_BYTES,
                    CertificatePublicKey::Ecdsa233,
                ),
                _ => return Err(EsCertificateError::InvalidCertificateBody),
            };

            let body_end = body_start.checked_add(body_len)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;
            let signed_body = source.get(body_start..body_end)
                .ok_or(EsCertificateError::InvalidCertificateBody)?;

            let mut identity = String::new();
            identity
                .try_reserve(issuer.len().saturating_add(subject.len()).saturating_add(1))
                .map_err(|_| EsCertificateError::AllocationFailed)?;
            identity.push_str(issuer);
            identity.push('-');
            identity.push_str(subject);
            if identity.len() > 64 {
                identity.truncate(64);
            }

            certificates.try_reserve(1)
                .map_err(|_| EsCertificateError::AllocationFailed)?;
            certificates.push(EsCertificate {
                issuer,
                subject,
                identity,
                certificate_id,
                signature_type,
                signature,
                signed_body,
                public_key_type,
                public_key,
            });
            cursor = body_end;
        }

        for (index, certificate) in certificates.iter().enumerate() {
            if certificates[..index]
                .iter()
                .any(|previous| previous.identity == certificate.identity)
            {
                return Err(EsCertificateError::DuplicateCertificate);
            }
        }

        Ok(Self { certificates })
    }

    /// Returns parsed certificates in the same order as the serialized input.
    pub fn certificates(&self) -> &[EsCertificate<'a>] {
        &self.certificates
    }

    /// Verifies every certificate up to the caller-supplied ES Root public key.
    ///
    /// A certificate with issuer Root is verified against root_public_key.
    /// Other certificates are verified against the certificate whose identity
    /// exactly matches their issuer string. A complete chain is required.
    pub fn verify(&self, root_public_key: &PublicKey) -> Result<(), EsCertificateError> {
        if self.certificates.is_empty() {
            return Err(EsCertificateError::EmptyChain);
        }

        let mut trusted = Vec::new();
        trusted.try_reserve_exact(self.certificates.len())
            .map_err(|_| EsCertificateError::AllocationFailed)?;
        trusted.resize(self.certificates.len(), false);

        let mut remaining = self.certificates.len();
        while remaining > 0 {
            let mut made_progress = false;

            for (index, certificate) in self.certificates.iter().enumerate() {
                if trusted[index] {
                    continue;
                }

                if certificate.issuer == "Root" {
                    verify_rsa_signature(
                        root_public_key,
                        certificate.signature_type,
                        certificate.signed_body,
                        certificate.signature,
                    )?;
                    trusted[index] = true;
                    remaining -= 1;
                    made_progress = true;
                    continue;
                }

                let parent_index = self
                    .certificates
                    .iter()
                    .position(|parent| parent.identity == certificate.issuer);
                let Some(parent_index) = parent_index else {
                    continue;
                };
                if !trusted[parent_index] {
                    continue;
                }

                let parent_key = match &self.certificates[parent_index].public_key {
                    CertificatePublicKey::Rsa4096(key)
                    | CertificatePublicKey::Rsa2048(key) => key,
                    CertificatePublicKey::Ecdsa233 => {
                        return Err(EsCertificateError::UnsupportedSignatureAlgorithm);
                    }
                };
                verify_rsa_signature(
                    parent_key,
                    certificate.signature_type,
                    certificate.signed_body,
                    certificate.signature,
                )?;
                trusted[index] = true;
                remaining -= 1;
                made_progress = true;
            }

            if !made_progress {
                return Err(EsCertificateError::MissingIssuer);
            }
        }

        Ok(())
    }

    /// Resolves a ticket issuer identity to its RSA signing key.
    ///
    /// Call verify successfully first. Ticket issuer names are the ES
    /// certificate identity (issuer-subject), not just the subject name.
    pub fn ticket_signing_key(
        &self,
        ticket_issuer: &[u8],
    ) -> Result<&PublicKey, EsCertificateError> {
        let ticket_issuer = core::str::from_utf8(ticket_issuer)
            .map_err(|_| EsCertificateError::InvalidCertificateName)?;
        let certificate = self
            .certificates
            .iter()
            .find(|certificate| certificate.identity == ticket_issuer)
            .ok_or(EsCertificateError::TicketIssuerNotFound)?;

        match &certificate.public_key {
            CertificatePublicKey::Rsa4096(key)
            | CertificatePublicKey::Rsa2048(key) => Ok(key),
            CertificatePublicKey::Ecdsa233 => {
                Err(EsCertificateError::TicketIssuerKeyUnsupported)
            }
        }
    }
}

fn parse_name(field: &[u8]) -> Result<&str, EsCertificateError> {
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(field.len());
    let name = field.get(..end).ok_or(EsCertificateError::InvalidCertificateName)?;
    if name.is_empty() || !name.iter().all(|byte| byte.is_ascii_graphic()) {
        return Err(EsCertificateError::InvalidCertificateName);
    }
    core::str::from_utf8(name).map_err(|_| EsCertificateError::InvalidCertificateName)
}

fn parse_rsa_public_key(
    modulus: &[u8],
    exponent: &[u8],
    bits: u32,
) -> Result<PublicKey, EsCertificateError> {
    if modulus.len() != (bits / 8) as usize
        || exponent.len() != RSA_PUBLIC_EXPONENT_BYTES
        || modulus.first().is_none_or(|byte| byte & 0x80 == 0)
    {
        return Err(EsCertificateError::InvalidRsaPublicKey);
    }

    let n = BoxedUint::from_be_slice(modulus, bits)
        .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
    let e = BoxedUint::from_be_slice(exponent, 32)
        .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
    PublicKey::new(n, e).map_err(|_| EsCertificateError::InvalidRsaPublicKey)
}

fn verify_rsa_signature(
    public_key: &PublicKey,
    signature_type: EsCertificateSignatureType,
    signed_body: &[u8],
    signature: &[u8],
) -> Result<(), EsCertificateError> {
    if !signature_type.is_rsa() {
        return Err(EsCertificateError::UnsupportedSignatureAlgorithm);
    }

    let verified = if signature_type.uses_sha1() {
        let digest = Sha1::digest(signed_body);
        public_key.verify(Pkcs1v15Sign::new::<Sha1>(), &digest, signature)
    } else {
        let digest = Sha256::digest(signed_body);
        public_key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, signature)
    };

    verified.map_err(|_| EsCertificateError::SignatureVerificationFailed)
}

fn read_u32_be(source: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = source.get(offset..end)?;
    let raw: [u8; 4] = bytes.try_into().ok()?;
    Some(u32::from_be_bytes(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_out_of_order_root_ca_xs_chain_and_resolves_ticket_issuer() {
        use rsa::pkcs8::DecodePublicKey;

        let chain_bytes = include_bytes!("../tests/fixtures/es_test_certificate_chain.bin");
        let root_pem = include_str!("../tests/fixtures/es_test_root_public.pem");
        let root_key = match PublicKey::from_public_key_pem(root_pem) {
            Ok(key) => key,
            Err(error) => panic!("test ES Root key failed to parse: {error:?}"),
        };
        let chain = match EsCertificateChain::parse(chain_bytes) {
            Ok(chain) => chain,
            Err(error) => panic!("valid out-of-order ES chain failed to parse: {error:?}"),
        };

        assert_eq!(chain.certificates().len(), 2);
        assert_eq!(chain.certificates()[0].issuer(), "Root-CA00000003");
        assert_eq!(chain.certificates()[0].subject(), "XS00000020");
        assert_eq!(chain.certificates()[0].identity(), "Root-CA00000003-XS00000020");
        assert_eq!(chain.certificates()[1].issuer(), "Root");
        assert_eq!(chain.certificates()[1].subject(), "CA00000003");
        assert!(chain.verify(&root_key).is_ok());
        assert!(chain.ticket_signing_key(b"Root-CA00000003-XS00000020").is_ok());
    }

    #[test]
    fn rejects_es_chain_when_a_signed_certificate_body_is_modified() {
        use rsa::pkcs8::DecodePublicKey;

        let mut chain_bytes =
            include_bytes!("../tests/fixtures/es_test_certificate_chain.bin").to_vec();
        // The XS certificate is first in this deliberately out-of-order chain.
        let xs_body_start = 0x140usize;
        chain_bytes[xs_body_start + 0x44] ^= 1;

        let root_pem = include_str!("../tests/fixtures/es_test_root_public.pem");
        let root_key = match PublicKey::from_public_key_pem(root_pem) {
            Ok(key) => key,
            Err(error) => panic!("test ES Root key failed to parse: {error:?}"),
        };
        let chain = match EsCertificateChain::parse(&chain_bytes) {
            Ok(chain) => chain,
            Err(error) => panic!("tampered chain should remain structurally parseable: {error:?}"),
        };

        assert_eq!(
            chain.verify(&root_key),
            Err(EsCertificateError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn rejects_empty_and_truncated_certificate_chains() {
        assert_eq!(
            EsCertificateChain::parse(&[]).err(),
            Some(EsCertificateError::EmptyChain)
        );
        assert_eq!(
            EsCertificateChain::parse(&[0u8; 3]).err(),
            Some(EsCertificateError::InvalidSignatureBlock)
        );
    }

    #[test]
    fn rejects_unknown_signature_identifiers() {
        assert_eq!(
            EsCertificateChain::parse(&[0xff, 0xff, 0xff, 0xff]).err(),
            Some(EsCertificateError::InvalidSignatureBlock)
        );
    }
}
