//! Bounded ES certificate-chain parsing and RSA ticket authentication.
//!
//! Retail Switch ES tickets are validated against the embedded, independently
//! cross-checked RSA-4096 Root public modulus. A matching optional prod.keys
//! entry is accepted; a conflicting override is rejected. No private Nintendo
//! key material is embedded. ECDSA certificates and signatures fail closed
//! until a Rust ECDSA verifier exists.

use crate::{
    es_rsa::{
        verify_rsa_pkcs1_sha1_detailed, verify_rsa_pkcs1_sha256_detailed,
        RsaVerificationError,
    },
    ticket::{ParsedTicket, TicketSignatureType},
};

pub const MAXIMUM_CERTIFICATE_CHAIN_BYTES: usize = 1024 * 1024;
pub const MAXIMUM_CERTIFICATES: usize = 32;
pub const MAXIMUM_CERTIFICATE_CHAIN_DEPTH: usize = 16;
pub const CERTIFICATE_HEADER_SIZE: usize = 0x88;
pub const CERTIFICATE_RSA2048_BODY_SIZE: usize = 0x1c0;
pub const CERTIFICATE_RSA4096_BODY_SIZE: usize = 0x2c0;
pub const CERTIFICATE_RSA2048_MODULUS_SIZE: usize = 0x100;
pub const CERTIFICATE_RSA4096_MODULUS_SIZE: usize = 0x200;
pub const CERTIFICATE_ROOT_ISSUER: &str = "Root";

const CERTIFICATE_ISSUER_OFFSET: usize = 0x00;
const CERTIFICATE_KEY_TYPE_OFFSET: usize = 0x40;
const CERTIFICATE_SUBJECT_OFFSET: usize = 0x44;
const CERTIFICATE_ID_OFFSET: usize = 0x84;
const CERTIFICATE_PUBLIC_KEY_OFFSET: usize = CERTIFICATE_HEADER_SIZE;
const RSA_PUBLIC_EXPONENT: [u8; 4] = [0x00, 0x01, 0x00, 0x01];

// Nintendo Switch retail ES Root CA RSA-4096 public modulus (exponent 65537).
// Byte-for-byte cross-checked against NSTool's kProdBroadOnRsaKeyAndCert
// production Root entry (jakcron/nstool, cfb826ca6c165fbcd816fd7949df88ef3d72a948)
// and the independent ROOT_CA_MODULUS copy in rom-converto, which cites
// upstream pki/prod.h (DevYukine/rom-converto, 1c893941b55e0d40eaeb7ef876461c2033ad7b6e).
// This is public verification material, never a private signing key.
const PRODUCTION_ROOT_SIGNING_MODULUS: [u8; CERTIFICATE_RSA4096_MODULUS_SIZE] = [
    0xf8, 0x24, 0x6c, 0x58, 0xba, 0xe7, 0x50, 0x03, 0x01, 0xfb, 0xb7, 0xc2, 0xeb, 0xe0, 0x01, 0x05,
    0x71, 0xda, 0x92, 0x23, 0x78, 0xf0, 0x51, 0x4e, 0xc0, 0x03, 0x1d, 0xd0, 0xd2, 0x1e, 0xd3, 0xd0,
    0x7e, 0xfc, 0x85, 0x20, 0x69, 0xb5, 0xde, 0x9b, 0xb9, 0x51, 0xa8, 0xbc, 0x90, 0xa2, 0x44, 0x92,
    0x6d, 0x37, 0x92, 0x95, 0xae, 0x94, 0x36, 0xaa, 0xa6, 0xa3, 0x02, 0x51, 0x0c, 0x7b, 0x1d, 0xed,
    0xd5, 0xfb, 0x20, 0x86, 0x9d, 0x7f, 0x30, 0x16, 0xf6, 0xbe, 0x65, 0xd3, 0x83, 0xa1, 0x6d, 0xb3,
    0x32, 0x1b, 0x95, 0x35, 0x18, 0x90, 0xb1, 0x70, 0x02, 0x93, 0x7e, 0xe1, 0x93, 0xf5, 0x7e, 0x99,
    0xa2, 0x47, 0x4e, 0x9d, 0x38, 0x24, 0xc7, 0xae, 0xe3, 0x85, 0x41, 0xf5, 0x67, 0xe7, 0x51, 0x8c,
    0x7a, 0x0e, 0x38, 0xe7, 0xeb, 0xaf, 0x41, 0x19, 0x1b, 0xcf, 0xf1, 0x7b, 0x42, 0xa6, 0xb4, 0xed,
    0xe6, 0xce, 0x8d, 0xe7, 0x31, 0x8f, 0x7f, 0x52, 0x04, 0xb3, 0x99, 0x0e, 0x22, 0x67, 0x45, 0xaf,
    0xd4, 0x85, 0xb2, 0x44, 0x93, 0x00, 0x8b, 0x08, 0xc7, 0xf6, 0xb7, 0xe5, 0x6b, 0x02, 0xb3, 0xe8,
    0xfe, 0x0c, 0x9d, 0x85, 0x9c, 0xb8, 0xb6, 0x82, 0x23, 0xb8, 0xab, 0x27, 0xee, 0x5f, 0x65, 0x38,
    0x07, 0x8b, 0x2d, 0xb9, 0x1e, 0x2a, 0x15, 0x3e, 0x85, 0x81, 0x80, 0x72, 0xa2, 0x3b, 0x6d, 0xd9,
    0x32, 0x81, 0x05, 0x4f, 0x6f, 0xb0, 0xf6, 0xf5, 0xad, 0x28, 0x3e, 0xca, 0x0b, 0x7a, 0xf3, 0x54,
    0x55, 0xe0, 0x3d, 0xa7, 0xb6, 0x83, 0x26, 0xf3, 0xec, 0x83, 0x4a, 0xf3, 0x14, 0x04, 0x8a, 0xc6,
    0xdf, 0x20, 0xd2, 0x85, 0x08, 0x67, 0x3c, 0xab, 0x62, 0xa2, 0xc7, 0xbc, 0x13, 0x1a, 0x53, 0x3e,
    0x0b, 0x66, 0x80, 0x6b, 0x1c, 0x30, 0x66, 0x4b, 0x37, 0x23, 0x31, 0xbd, 0xc4, 0xb0, 0xca, 0xd8,
    0xd1, 0x1e, 0xe7, 0xbb, 0xd9, 0x28, 0x55, 0x48, 0xaa, 0xec, 0x1f, 0x66, 0xe8, 0x21, 0xb3, 0xc8,
    0xa0, 0x47, 0x69, 0x00, 0xc5, 0xe6, 0x88, 0xe8, 0x0c, 0xce, 0x3c, 0x61, 0xd6, 0x9c, 0xbb, 0xa1,
    0x37, 0xc6, 0x60, 0x4f, 0x7a, 0x72, 0xdd, 0x8c, 0x7b, 0x3e, 0x3d, 0x51, 0x29, 0x0d, 0xaa, 0x6a,
    0x59, 0x7b, 0x08, 0x1f, 0x9d, 0x36, 0x33, 0xa3, 0x46, 0x7a, 0x35, 0x61, 0x09, 0xac, 0xa7, 0xdd,
    0x7d, 0x2e, 0x2f, 0xb2, 0xc1, 0xae, 0xb8, 0xe2, 0x0f, 0x48, 0x92, 0xd8, 0xb9, 0xf8, 0xb4, 0x6f,
    0x4e, 0x3c, 0x11, 0xf4, 0xf4, 0x7d, 0x8b, 0x75, 0x7d, 0xfe, 0xfe, 0xa3, 0x89, 0x9c, 0x33, 0x59,
    0x5c, 0x5e, 0xfd, 0xeb, 0xcb, 0xab, 0xe8, 0x41, 0x3e, 0x3a, 0x9a, 0x80, 0x3c, 0x69, 0x35, 0x6e,
    0xb2, 0xb2, 0xad, 0x5c, 0xc4, 0xc8, 0x58, 0x45, 0x5e, 0xf5, 0xf7, 0xb3, 0x06, 0x44, 0xb4, 0x7c,
    0x64, 0x06, 0x8c, 0xdf, 0x80, 0x9f, 0x76, 0x02, 0x5a, 0x2d, 0xb4, 0x46, 0xe0, 0x3d, 0x7c, 0xf6,
    0x2f, 0x34, 0xe7, 0x02, 0x45, 0x7b, 0x02, 0xa4, 0xcf, 0x5d, 0x9d, 0xd5, 0x3c, 0xa5, 0x3a, 0x7c,
    0xa6, 0x29, 0x78, 0x8c, 0x67, 0xca, 0x08, 0xbf, 0xec, 0xca, 0x43, 0xa9, 0x57, 0xad, 0x16, 0xc9,
    0x4e, 0x1c, 0xd8, 0x75, 0xca, 0x10, 0x7d, 0xce, 0x7e, 0x01, 0x18, 0xf0, 0xdf, 0x6b, 0xfe, 0xe5,
    0x1d, 0xdb, 0xd9, 0x91, 0xc2, 0x6e, 0x60, 0xcd, 0x48, 0x58, 0xaa, 0x59, 0x2c, 0x82, 0x00, 0x75,
    0xf2, 0x9f, 0x52, 0x6c, 0x91, 0x7c, 0x6f, 0xe5, 0x40, 0x3e, 0xa7, 0xd4, 0xa5, 0x0c, 0xec, 0x3b,
    0x73, 0x84, 0xde, 0x88, 0x6e, 0x82, 0xd2, 0xeb, 0x4d, 0x4e, 0x42, 0xb5, 0xf2, 0xb1, 0x49, 0xa8,
    0x1e, 0xa7, 0xce, 0x71, 0x44, 0xdc, 0x29, 0x94, 0xcf, 0xc4, 0x4e, 0x1f, 0x91, 0xcb, 0xd4, 0x95,
];
const RSA4096_KEY_TYPE: u32 = 0;
const RSA2048_KEY_TYPE: u32 = 1;
const ECDSA240_KEY_TYPE: u32 = 2;
const MAXIMUM_PKI_ROOT_KEY_FILE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PkiRootKeyError {
    InputTooLarge,
    Missing,
    Duplicate,
    InvalidHex,
    InvalidModulus,
    UntrustedOverride,
}

/// Public RSA-4096 root modulus used as a retail ES trust anchor.
/// This may be the pinned built-in key or an exact matching key-file copy.
pub struct PkiRootModulus([u8; CERTIFICATE_RSA4096_MODULUS_SIZE]);

impl PkiRootModulus {
    pub fn as_bytes(&self) -> &[u8; CERTIFICATE_RSA4096_MODULUS_SIZE] {
        &self.0
    }
}

/// Resolve the retail ES trust anchor used by ordinary production Switch titles.
/// A normal prod.keys file need not contain the non-standard
/// pki_root_sign_key_modulus entry: the retail Root public key is built in.
/// If a key file does contain that entry, it must match the pinned retail key;
/// a caller-controlled replacement trust root is rejected. Development roots
/// require a separate explicit development-mode design and are not accepted here.
pub fn resolve_pki_root_modulus(contents: &[u8]) -> Result<PkiRootModulus, PkiRootKeyError> {
    match parse_pki_root_modulus(contents) {
        Ok(supplied) if supplied.as_bytes() == &PRODUCTION_ROOT_SIGNING_MODULUS => Ok(supplied),
        Ok(_) => Err(PkiRootKeyError::UntrustedOverride),
        Err(PkiRootKeyError::Missing) => Ok(PkiRootModulus(PRODUCTION_ROOT_SIGNING_MODULUS)),
        Err(error) => Err(error),
    }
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
        && lhs.iter().zip(rhs.iter()).all(|(left, right)| {
            let left = if (b'A'..=b'Z').contains(left) {
                *left + (b'a' - b'A')
            } else {
                *left
            };
            let right = if (b'A'..=b'Z').contains(right) {
                *right + (b'a' - b'A')
            } else {
                *right
            };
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

fn decode_hex_512(value: &[u8]) -> Option<[u8; CERTIFICATE_RSA4096_MODULUS_SIZE]> {
    if value.len() != CERTIFICATE_RSA4096_MODULUS_SIZE * 2 {
        return None;
    }
    let mut output = [0u8; CERTIFICATE_RSA4096_MODULUS_SIZE];
    for index in 0..output.len() {
        let high = hex_nibble(value[index * 2])?;
        let low = hex_nibble(value[index * 2 + 1])?;
        output[index] = (high << 4) | low;
    }
    Some(output)
}

/// Parse the exact public `pki_root_sign_key_modulus` entry from a caller-owned
/// prod.keys/dev.keys byte slice. Private key entries are ignored and never read.
pub fn parse_pki_root_modulus(contents: &[u8]) -> Result<PkiRootModulus, PkiRootKeyError> {
    if contents.len() > MAXIMUM_PKI_ROOT_KEY_FILE_BYTES {
        return Err(PkiRootKeyError::InputTooLarge);
    }

    let mut candidate = None;
    let mut position = 0usize;
    while position < contents.len() {
        let mut line_end = position;
        while line_end < contents.len() && contents[line_end] != b'\n' {
            line_end += 1;
        }
        let line = trim_ascii(&contents[position..line_end]);
        if !line.is_empty() && line[0] != b'#' && line[0] != b';' {
            if let Some(equals) = line.iter().position(|byte| *byte == b'=') {
                let name = trim_ascii(&line[..equals]);
                if ascii_equal_ignore_case(name, b"pki_root_sign_key_modulus") {
                    if candidate.is_some() {
                        return Err(PkiRootKeyError::Duplicate);
                    }
                    let value = trim_ascii(&line[equals + 1..]);
                    candidate = Some(decode_hex_512(value).ok_or(PkiRootKeyError::InvalidHex)?);
                }
            }
        }
        position = if line_end < contents.len() { line_end + 1 } else { contents.len() };
    }

    let modulus = candidate.ok_or(PkiRootKeyError::Missing)?;
    if modulus[0] & 0x80 == 0 || modulus[CERTIFICATE_RSA4096_MODULUS_SIZE - 1] & 1 == 0 {
        return Err(PkiRootKeyError::InvalidModulus);
    }
    Ok(PkiRootModulus(modulus))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertificatePublicKeyType {
    Rsa4096,
    Rsa2048,
}

impl CertificatePublicKeyType {
    pub const fn modulus_size(self) -> usize {
        match self {
            Self::Rsa4096 => CERTIFICATE_RSA4096_MODULUS_SIZE,
            Self::Rsa2048 => CERTIFICATE_RSA2048_MODULUS_SIZE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketPkiError {
    InputTooLarge,
    TooManyCertificates,
    TruncatedSignatureBlock,
    UnsupportedSignatureType(u32),
    TruncatedCertificateHeader,
    TruncatedCertificatePublicKey,
    UnsupportedCertificatePublicKeyType(u32),
    UnsupportedEcdsaPublicKey,
    InvalidCertificateName,
    InvalidRsaModulus,
    UnsupportedRsaPublicExponent,
    DuplicateCertificateSubject,
    InvalidRootModulus,
    TicketIssuerNotFound,
    TicketSignerTypeMismatch,
    CertificateIssuerNotFound,
    CertificateChainCycle,
    CertificateChainTooDeep,
    UnsupportedEcdsaSignature,
    /// The ticket body failed RSA verification with its resolved signer key.
    TicketSignatureVerificationFailed,
    /// Detailed, non-secret ticket RSA failure context for device diagnostics.
    TicketSignatureVerificationFailedDetailed {
        stage: RsaVerificationError,
        signature_type: u32,
        signature_len: usize,
        signer_modulus_len: usize,
        signed_body_offset: usize,
        signed_body_len: usize,
        section_header_offset: u32,
    },
    /// A certificate's signed body failed RSA verification with its resolved issuer key.
    CertificateSignatureVerificationFailed { certificate_id: u32 },
    /// Non-secret stage details for a failed issuer-certificate signature check.
    CertificateSignatureVerificationFailedDetailed {
        certificate_id: u32,
        stage: RsaVerificationError,
        signature_type: u32,
        signature_len: usize,
        issuer_modulus_len: usize,
        signed_body_len: usize,
    },
    /// Internal low-level mismatch, mapped to the ticket or certificate context by callers.
    SignatureVerificationFailed,
}

/// A parsed RSA certificate record. All fields are borrowed from the exact
/// original certificate-chain bytes; parsing alone does not authenticate it.
pub struct ParsedEsCertificate<'a> {
    signature_type: TicketSignatureType,
    signature: &'a [u8],
    body: &'a [u8],
    issuer: &'a str,
    subject: &'a str,
    certificate_id: u32,
    public_key_type: CertificatePublicKeyType,
    modulus: &'a [u8],
    exponent: &'a [u8; 4],
}

impl<'a> ParsedEsCertificate<'a> {
    pub const fn signature_type(&self) -> TicketSignatureType {
        self.signature_type
    }

    pub fn signature(&self) -> &'a [u8] {
        self.signature
    }

    pub fn signed_body(&self) -> &'a [u8] {
        self.body
    }

    pub fn issuer(&self) -> &'a str {
        self.issuer
    }

    pub fn subject(&self) -> &'a str {
        self.subject
    }

    pub const fn certificate_id(&self) -> u32 {
        self.certificate_id
    }

    pub const fn public_key_type(&self) -> CertificatePublicKeyType {
        self.public_key_type
    }

    pub fn modulus(&self) -> &'a [u8] {
        self.modulus
    }

    pub fn exponent(&self) -> &'a [u8; 4] {
        self.exponent
    }
}

/// Bounded chain view. Certificate records remain borrowed and untrusted until
/// `authenticate_ticket` validates the complete issuer path to the supplied root.
pub struct ParsedCertificateChain<'a> {
    certificates: Vec<ParsedEsCertificate<'a>>,
}

impl<'a> ParsedCertificateChain<'a> {
    pub fn certificates(&self) -> &[ParsedEsCertificate<'a>] {
        &self.certificates
    }

    pub fn len(&self) -> usize {
        self.certificates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.certificates.is_empty()
    }

    /// Resolve the full ES certificate identifier, which is the certificate's
    /// issuer name, a hyphen, and its local subject name. Ticket issuers and
    /// child-certificate issuers refer to this joined identity, not to the
    /// subject field by itself.
    fn find_identity(&self, identity: &str) -> Option<usize> {
        self.certificates.iter().position(|certificate| {
            // Standard Switch ES chains keep the local subject and issuer in
            // separate fields. Also retain compatibility with already-issued
            // signed records whose subject field contains the fully qualified
            // identifier; those records still have to pass signature checks.
            certificate.subject == identity
                || identity.strip_prefix(certificate.issuer)
                    .and_then(|suffix| suffix.strip_prefix('-'))
                    == Some(certificate.subject)
        })
    }
}

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn decode_fixed_name(bytes: &[u8]) -> Result<&str, TicketPkiError> {
    let name_end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    if bytes[name_end..].iter().any(|byte| *byte != 0) {
        return Err(TicketPkiError::InvalidCertificateName);
    }
    let name = core::str::from_utf8(&bytes[..name_end])
        .map_err(|_| TicketPkiError::InvalidCertificateName)?;
    if name.is_empty() || name.bytes().any(|byte| !(0x20..=0x7e).contains(&byte)) {
        return Err(TicketPkiError::InvalidCertificateName);
    }
    Ok(name)
}

fn rsa_certificate_body_size(key_type: u32) -> Result<(CertificatePublicKeyType, usize), TicketPkiError> {
    match key_type {
        RSA4096_KEY_TYPE => Ok((CertificatePublicKeyType::Rsa4096, CERTIFICATE_RSA4096_BODY_SIZE)),
        RSA2048_KEY_TYPE => Ok((CertificatePublicKeyType::Rsa2048, CERTIFICATE_RSA2048_BODY_SIZE)),
        ECDSA240_KEY_TYPE => Err(TicketPkiError::UnsupportedEcdsaPublicKey),
        other => Err(TicketPkiError::UnsupportedCertificatePublicKeyType(other)),
    }
}

/// Parse a concatenated ES `.cert` chain. Each record is one big-endian
/// SignatureBlock followed by an RSA CertificateBody. The parser rejects
/// unknown key types, malformed names, duplicate subjects and unbounded input.
pub fn parse_certificate_chain(bytes: &[u8]) -> Result<ParsedCertificateChain<'_>, TicketPkiError> {
    if bytes.len() > MAXIMUM_CERTIFICATE_CHAIN_BYTES {
        return Err(TicketPkiError::InputTooLarge);
    }

    let mut certificates = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        if certificates.len() >= MAXIMUM_CERTIFICATES {
            return Err(TicketPkiError::TooManyCertificates);
        }
        let signature_type_end = offset.checked_add(4).ok_or(TicketPkiError::TruncatedSignatureBlock)?;
        let signature_type_bytes = bytes.get(offset..signature_type_end)
            .ok_or(TicketPkiError::TruncatedSignatureBlock)?;
        let raw_signature_type = u32::from_be_bytes([
            signature_type_bytes[0],
            signature_type_bytes[1],
            signature_type_bytes[2],
            signature_type_bytes[3],
        ]);
        let signature_type = TicketSignatureType::from_raw(raw_signature_type)
            .ok_or(TicketPkiError::UnsupportedSignatureType(raw_signature_type))?;
        let envelope_end = offset.checked_add(signature_type.envelope_size())
            .ok_or(TicketPkiError::TruncatedSignatureBlock)?;
        if envelope_end > bytes.len() {
            return Err(TicketPkiError::TruncatedSignatureBlock);
        }

        let body_header_end = envelope_end.checked_add(CERTIFICATE_HEADER_SIZE)
            .ok_or(TicketPkiError::TruncatedCertificateHeader)?;
        let body_header = bytes.get(envelope_end..body_header_end)
            .ok_or(TicketPkiError::TruncatedCertificateHeader)?;
        let raw_key_type = read_u32_be(body_header, CERTIFICATE_KEY_TYPE_OFFSET);
        let (public_key_type, body_size) = rsa_certificate_body_size(raw_key_type)?;
        let body_end = envelope_end.checked_add(body_size)
            .ok_or(TicketPkiError::TruncatedCertificatePublicKey)?;
        let body = bytes.get(envelope_end..body_end)
            .ok_or(TicketPkiError::TruncatedCertificatePublicKey)?;

        let key_block_size = public_key_type.modulus_size() + 4 + 0x34;
        if body_size != CERTIFICATE_HEADER_SIZE + key_block_size {
            return Err(TicketPkiError::TruncatedCertificatePublicKey);
        }
        let issuer = decode_fixed_name(&body[CERTIFICATE_ISSUER_OFFSET..CERTIFICATE_ISSUER_OFFSET + 0x40])?;
        let subject = decode_fixed_name(&body[CERTIFICATE_SUBJECT_OFFSET..CERTIFICATE_SUBJECT_OFFSET + 0x40])?;
        let certificate_id = read_u32_be(body, CERTIFICATE_ID_OFFSET);

        let key_start = CERTIFICATE_PUBLIC_KEY_OFFSET;
        let key_end = key_start + public_key_type.modulus_size();
        let modulus = &body[key_start..key_end];
        let exponent: &[u8; 4] = body[key_end..key_end + 4]
            .try_into()
            .map_err(|_| TicketPkiError::TruncatedCertificatePublicKey)?;
        if exponent != &RSA_PUBLIC_EXPONENT {
            return Err(TicketPkiError::UnsupportedRsaPublicExponent);
        }
        if modulus[0] & 0x80 == 0 || modulus[modulus.len() - 1] & 1 == 0 {
            return Err(TicketPkiError::InvalidRsaModulus);
        }

        if certificates.iter().any(|existing: &ParsedEsCertificate<'_>| {
            existing.issuer == issuer && existing.subject == subject
        }) {
            return Err(TicketPkiError::DuplicateCertificateSubject);
        }

        let signature_start = offset + 4;
        let signature_end = signature_start + signature_type.signature_size();
        let signature = &bytes[signature_start..signature_end];
        certificates.try_reserve(1).map_err(|_| TicketPkiError::InputTooLarge)?;
        certificates.push(ParsedEsCertificate {
            signature_type,
            signature,
            body,
            issuer,
            subject,
            certificate_id,
            public_key_type,
            modulus,
            exponent,
        });
        offset = body_end;
    }

    Ok(ParsedCertificateChain { certificates })
}

fn verify_certificate_signature(
    certificate: &ParsedEsCertificate<'_>,
    issuer_modulus: &[u8],
) -> Result<(), TicketPkiError> {
    let expected_size = match certificate.signature_type {
        TicketSignatureType::Rsa2048Sha1 | TicketSignatureType::Rsa2048Sha256 => CERTIFICATE_RSA2048_MODULUS_SIZE,
        TicketSignatureType::Rsa4096Sha1 | TicketSignatureType::Rsa4096Sha256 => CERTIFICATE_RSA4096_MODULUS_SIZE,
        TicketSignatureType::EcdsaSha1 | TicketSignatureType::EcdsaSha256 => {
            return Err(TicketPkiError::UnsupportedEcdsaSignature)
        }
    };
    if issuer_modulus.len() != expected_size {
        return Err(TicketPkiError::UnsupportedSignatureType(certificate.signature_type.raw_value()));
    }
    let verification = match certificate.signature_type {
        TicketSignatureType::Rsa2048Sha1 | TicketSignatureType::Rsa4096Sha1 => {
            verify_rsa_pkcs1_sha1_detailed(
                certificate.signature,
                issuer_modulus,
                certificate.body,
            )
        }
        TicketSignatureType::Rsa2048Sha256 | TicketSignatureType::Rsa4096Sha256 => {
            verify_rsa_pkcs1_sha256_detailed(
                certificate.signature,
                issuer_modulus,
                certificate.body,
            )
        }
        TicketSignatureType::EcdsaSha1 | TicketSignatureType::EcdsaSha256 => {
            return Err(TicketPkiError::UnsupportedEcdsaSignature)
        }
    };
    verification.map_err(|stage| {
        TicketPkiError::CertificateSignatureVerificationFailedDetailed {
            certificate_id: certificate.certificate_id,
            stage,
            signature_type: certificate.signature_type.raw_value(),
            signature_len: certificate.signature.len(),
            issuer_modulus_len: issuer_modulus.len(),
            signed_body_len: certificate.body.len(),
        }
    })
}

fn verify_ticket_signature(
    ticket: &ParsedTicket<'_>,
    modulus: &[u8],
) -> Result<(), TicketPkiError> {
    let expected_size = match ticket.signature_type() {
        TicketSignatureType::Rsa2048Sha1 | TicketSignatureType::Rsa2048Sha256 => CERTIFICATE_RSA2048_MODULUS_SIZE,
        TicketSignatureType::Rsa4096Sha1 | TicketSignatureType::Rsa4096Sha256 => CERTIFICATE_RSA4096_MODULUS_SIZE,
        TicketSignatureType::EcdsaSha1 | TicketSignatureType::EcdsaSha256 => {
            return Err(TicketPkiError::UnsupportedEcdsaSignature)
        }
    };
    if modulus.len() != expected_size {
        return Err(TicketPkiError::UnsupportedSignatureType(ticket.signature_type().raw_value()));
    }

    let verification = match ticket.signature_type() {
        TicketSignatureType::Rsa2048Sha1 | TicketSignatureType::Rsa4096Sha1 => {
            verify_rsa_pkcs1_sha1_detailed(ticket.signature(), modulus, ticket.signed_ticket_body())
        }
        TicketSignatureType::Rsa2048Sha256 | TicketSignatureType::Rsa4096Sha256 => {
            verify_rsa_pkcs1_sha256_detailed(ticket.signature(), modulus, ticket.signed_ticket_body())
        }
        TicketSignatureType::EcdsaSha1 | TicketSignatureType::EcdsaSha256 => {
            return Err(TicketPkiError::UnsupportedEcdsaSignature)
        }
    };

    verification.map_err(|stage| {
        TicketPkiError::TicketSignatureVerificationFailedDetailed {
            stage,
            signature_type: ticket.signature_type().raw_value(),
            signature_len: ticket.signature().len(),
            signer_modulus_len: modulus.len(),
            signed_body_offset: ticket.signature_body_offset(),
            signed_body_len: ticket.signed_ticket_body().len(),
            section_header_offset: ticket.section_header_offset(),
        }
    })
}

fn verify_certificate_path(
    leaf_index: usize,
    chain: &ParsedCertificateChain<'_>,
    root: &PkiRootModulus,
) -> Result<(), TicketPkiError> {
    let mut visited = [false; MAXIMUM_CERTIFICATES];
    let mut current_index = leaf_index;

    for _ in 0..MAXIMUM_CERTIFICATE_CHAIN_DEPTH {
        if current_index >= chain.certificates.len() {
            return Err(TicketPkiError::CertificateIssuerNotFound);
        }
        if visited[current_index] {
            return Err(TicketPkiError::CertificateChainCycle);
        }
        visited[current_index] = true;

        let certificate = &chain.certificates[current_index];
        if certificate.issuer == CERTIFICATE_ROOT_ISSUER {
            verify_certificate_signature(certificate, root.as_bytes())?;
            return Ok(());
        }

        let issuer_index = chain.find_identity(certificate.issuer)
            .ok_or(TicketPkiError::CertificateIssuerNotFound)?;
        if visited[issuer_index] {
            return Err(TicketPkiError::CertificateChainCycle);
        }
        let issuer_certificate = &chain.certificates[issuer_index];
        verify_certificate_signature(certificate, issuer_certificate.modulus)?;
        current_index = issuer_index;
    }

    Err(TicketPkiError::CertificateChainTooDeep)
}

fn ticket_signer_subject_matches_title_key_type(
    subject: &str,
    title_key_type: crate::ticket::TicketTitleKeyType,
) -> bool {
    match title_key_type {
        crate::ticket::TicketTitleKeyType::Aes128Cbc => {
            subject == "XS00000020" || subject.ends_with("-XS00000020")
        }
        crate::ticket::TicketTitleKeyType::Rsa2048 => {
            subject == "XS00000021"
                || subject == "XS00000024"
                || subject.ends_with("-XS00000021")
                || subject.ends_with("-XS00000024")
        }
    }
}

/// Opaque proof that the ticket signature and its complete RSA certificate
/// issuer chain have been validated against the caller-supplied public root.
pub struct AuthenticatedTicket<'a> {
    ticket: ParsedTicket<'a>,
}

impl AuthenticatedTicket<'_> {
    pub fn rights_id(&self) -> &[u8; 16] {
        self.ticket.rights_id()
    }

    pub fn title_key_type(&self) -> crate::ticket::TicketTitleKeyType {
        self.ticket.title_key_type()
    }

    pub fn common_key_id(&self) -> u8 {
        self.ticket.common_key_id()
    }

    pub fn ticket_id(&self) -> u64 {
        self.ticket.ticket_id()
    }

    pub fn account_id(&self) -> u32 {
        self.ticket.account_id()
    }

    pub fn encrypted_title_key_block(&self) -> &[u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE] {
        self.ticket.encrypted_title_key_block()
    }

    pub fn encrypted_common_title_key(&self) -> Option<&[u8; crate::ticket::TICKET_COMMON_TITLE_KEY_SIZE]> {
        self.ticket.encrypted_common_title_key()
    }

    pub fn personalized_title_key_ciphertext(
        &self,
    ) -> Option<&[u8; crate::ticket::TICKET_TITLE_KEY_BLOCK_SIZE]> {
        self.ticket.personalized_title_key_ciphertext()
    }
}

/// Verify the certificate chain and ticket signature without consuming the
/// parsed ticket. This is useful for diagnostics and carefully scoped fallback
/// decisions; success or failure does not change the ParsedTicket's untrusted
/// status and never creates an AuthenticatedTicket capability.
pub fn verify_ticket_signature_with_chain(
    ticket: &ParsedTicket<'_>,
    chain: &ParsedCertificateChain<'_>,
    root: &PkiRootModulus,
) -> Result<(), TicketPkiError> {
    let issuer = decode_fixed_name(ticket.issuer())?;
    if issuer == CERTIFICATE_ROOT_ISSUER {
        return Err(TicketPkiError::TicketSignerTypeMismatch);
    }

    let leaf_index = chain.find_identity(issuer)
        .ok_or(TicketPkiError::TicketIssuerNotFound)?;
    let leaf = &chain.certificates[leaf_index];
    if !ticket_signer_subject_matches_title_key_type(
        leaf.subject,
        ticket.title_key_type(),
    ) {
        return Err(TicketPkiError::TicketSignerTypeMismatch);
    }

    // A signer key is usable only after its entire issuer path has verified
    // up to the pinned retail root.
    verify_certificate_path(leaf_index, chain, root)?;
    verify_ticket_signature(ticket, leaf.modulus)
}

/// Authenticate a parsed ticket and consume its untrusted wrapper. The
/// returned capability is created only after the certificate path and ticket
/// RSA signature both pass.
pub fn authenticate_ticket<'a>(
    ticket: ParsedTicket<'a>,
    chain: &ParsedCertificateChain<'_>,
    root: &PkiRootModulus,
) -> Result<AuthenticatedTicket<'a>, TicketPkiError> {
    verify_ticket_signature_with_chain(&ticket, chain, root)?;
    Ok(AuthenticatedTicket { ticket })
}

pub fn abi_self_check() -> bool {
    MAXIMUM_CERTIFICATE_CHAIN_BYTES == 1024 * 1024
        && MAXIMUM_CERTIFICATES == 32
        && MAXIMUM_CERTIFICATE_CHAIN_DEPTH <= MAXIMUM_CERTIFICATES
        && CERTIFICATE_HEADER_SIZE == 0x88
        && CERTIFICATE_RSA2048_BODY_SIZE == 0x1c0
        && CERTIFICATE_RSA4096_BODY_SIZE == 0x2c0
        && RSA_PUBLIC_EXPONENT == [0x00, 0x01, 0x00, 0x01]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT_MODULUS_HEX: &str = "bf3b9938a19e21278a1f6e41fb027f1866fc082eba609170bfef70b83c53efb74a4a28a9d89a2d3af55a2a73348b15b37c548310bca3c517a0adddf38ac21fb85bff83a60f80f18ab038eaa7171ac17680cf4a52768cf2b0bfbcc85ff05b7057f14bb3ace43c472aed1841df1205c1469d1832a8560a58c7e423ce4a11d79fd54f2859909bb01b8707188e8555557c91c851012f1d76b6e5156945c6bb7954d4931cffc8866e32360431c1a6fa9415198217145393a3c4edd36c8a67e0f443ade285837a912b12699a481ac6fbd0da03a7fbb860d7c8ae308a32e6c59a9464af35a95fb38b6f284b186bd1ad6617f1d6afe8e574dc726fcb9c006cccd9a47b21896dfb1d6b4752ae74e32eda45000e8737363a87565150168d69670cc8b286eb13aeae27ca7c9b1ad8f33399564b77bd3d635db220a38d21bbf16f386d2e2739eca475ae02c3cc1c1cf0e76c1fac307ce18b64fa37210c2ad23b4cdbdd320740d34dbba84fb1b8ad88df6aeb46c8af94c6841a36b3f5d1c970c36226df72590c94952c4f518636afb51a05c9fe09fba9d587e01c7d03a11184a9094acc8a2959b682f5793710b1a2a700740860d608aced6b552ed471770a65500d6a798bd6f3badd9591130f23973b8e74b2ff46a6f4aea2263e6d1da39f8e7d7a0f34651093baa552fa74f05bcd90cde053405184da79c7ee21c3f0e9d5b532448d2c1151cf";
    const LEAF_MODULUS_HEX: &str = "def75010b5ecca77b3961bba8d9d6d8a41d799bd9eabf884788fd2a3fa49a995aee04bd8bdd1a065a2b8d328dea23e549bf345e2d654b4f66bfc0b20c6a3bb9bd3a28e3b713570023cc0a8c8c174f664ef74717db418e8076497ca9f052b791f1a6e7d865b7303365a8eb29519118230575df48af05bc6ed1775fe3cc2b3aad909c31d0c906a6c909364fc893c4c02626baad7b92a189bddafa3b01c94bbc4f477fd31b9583dc3462a11cdd3702b3116adf128f78308487ec832ad06a810d71bd42ec3d0dd5447cf9844521729fa2a31f9f481b917b76350996ede4e3fe1a2c385f2b09548b84e8dd4e334843d07ce83417a7858224a30edb8f07575fdd36c8d";
    const CERT_SIGNATURE_HEX: &str = "1d425e1201528e104cc711350bc72977d738209866ee360a3f7cac54e8801c525ec9a8e806ff5dfe11d13192e8a1990692eab776c72423bad370736e2e650aeed50dafcc0cc20bf208f645b236a0b98f1fd58a7e1918f4c024b45ee93bd3956ea4e885563c2650b2ab1804e1ebc06bc0185a181651422446001f4efe600ce1dfc4b0b38f3d65d6509c48b72a2112f774c3fff35879d4c2670fd66afec201c5dbe4867844140a0f22dd95f57ca2eb5a54db99c61d29134aaec6d2faf708fb4a4ed1afdfafa7166861f64815ff83fc3b097e03ea91a066de9b72551b5db6782ae5ac1808539b3e2105573c2902121a140b5c58261d1140c2c6cd6f508afa6201618102645a675a22d437444ea23504a6b350a96acfbfe9a28be0ab80b135524308fb779903e3df0eddcf81cd8b6a78cc869c7bbbb4dd93f50cce2ab85895a09a71cbc49abf1333364b511e25ecabe077307d8f0b67f9f667ce9d64038cfd919c8f8ef36e888e2598320570517e7f00582838d4d925fc701efbf4c1f9cf68dadb5dfe8fa2efbae2c0c4d6c2a8c32d239dc85437d5c51adbd542fae50c669f267a14285be4f96dc21d688e217aabf56a781b783daa07e2a1923117fec53dac32b7958f00d857dcbf792d2254c342a97d726068fb491f758247fbfe0bf2e220b522fad649a8940e777cb424e294910918a5cd8f8026fdb4f846b90e00e87ff30e6738";
    const TICKET_SIGNATURE_HEX: &str = "64071371d7d4992edc17c4236b11bc5eb1f4163c792f28d1fed1837fd6bab85959ec98c330e30d7636e69c383a24e8caf91feae2657cb9bbb5189ad1a8f558c5d33d33be5660dfe741763561665d6d2c7773ffcd4a1bfd758036e1d468228cb5a165955eb33d0f16a0bd1d284edd6a484f3d0c1a89f1d6303b58d05123cbb1321ddac3b3ba7b99c852be79c503b7a0fd0c4472ef3a3d56a9cdc9e274c8f41c19ffd7bb85fc2f5e407f4806803bd9ceb9ed2b0305dd2de63ba4162cedd8e430acd3a1c18b2836e70d0ee893a2fe993bcf13ff2f4b958a4de545abd79d3b0e0ab081a00dc81560efe60cbabfd959698a24c82c9fbbd1800e02a673a28e7ca75979";

    fn decode_hex(value: &str) -> Vec<u8> {
        fn nibble(value: u8) -> u8 {
            match value {
                b'0'..=b'9' => value - b'0',
                b'a'..=b'f' => value - b'a' + 10,
                b'A'..=b'F' => value - b'A' + 10,
                _ => panic!("invalid test hex"),
            }
        }
        value.as_bytes().chunks_exact(2)
            .map(|pair| (nibble(pair[0]) << 4) | nibble(pair[1]))
            .collect()
    }

    const RETAIL_CA_CERTIFICATE_HEX: &str = "00010003704138efbbbda16a987dd901326d1c9459484c88a2861b91a312587ae70ef6237ec50e1032dc39dde89a96a8e859d76a98a6e7e36a0cfe352ca893058234ff833fcb3b03811e9f0dc0d9a52f8045b4b2f9411b67a51c44b5ef8ce77bd6d56ba75734a1856de6d4bed6d3a242c7c8791b3422375e5c779abf072f7695efa0f75bcb83789fc30e3fe4cc8392207840638949c7f688565f649b74d63d8d58ffadda571e9554426b1318fc468983d4c8a5628b06b6fc5d507c13e7a18ac1511eb6d62ea5448f83501447a9afb3ecc2903c9dd52f922ac9acdbef58c6021848d96e208732d3d1d9d9ea440d91621c7a99db8843c59c1f2e2c7d9b577d512c166d6f7e1aad4a774a37447e78fe2021e14a95d112a068ada019f463c7a55685aabb6888b9246483d18b9c806f474918331782344a4b8531334b26303263d9d2eb4f4bb99602b352f6ae4046c69a5e7e8e4a18ef9bc0a2ded61310417012fd824cc116cfb7c4c1f7ec7177a17446cbde96f3edd88fcd052f0b888a45fdaf2b631354f40d16e5fa9c2c4eda98e798d15e6046dc5363f3096b2c607a9d8dd55b1502a6ac7d3cc8d8c575998e7d796910c804c495235057e91ecd2637c9c1845151ac6b9a0490ae3ec6f47740a0db0ba36d075956cee7354ea3e9a4f2720b26550c7d394324bc0cb7e9317d8a8661f42191ff10b08256ce3fd25b745e5194906b4d61cb4c2e000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000526f6f7400000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001434130303030303030330000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000007be8ef6cb279c9e2eee121c6eaf44ff639f88f078b4b77ed9f9560b0358281b50e55ab721115a177703c7a30fe3ae9ef1c60bc1d974676b23a68cc04b198525bc968f11de2db50e4d9e7f071e562dae2092233e9d363f61dd7c19ff3a4a91e8f6553d471dd7b84b9f1b8ce7335f0f5540563a1eab83963e09be901011f99546361287020e9cc0dab487f140d6626a1836d27111f2068de4772149151cf69c61ba60ef9d949a0f71f5499f2d39ad28c7005348293c431ffbd33f6bca60dc7195ea2bcc56d200baf6d06d09c41db8de9c720154ca4832b69c08c69cd3b073a0063602f462d338061a5ea6c915cd5623579c3eb64ce44ef586d14baaa8834019b3eebeed3790001000100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    const RETAIL_XS_CERTIFICATE_HEX: &str = "00010004969fe8288da6b9dd52c7bd63642a4a9ae5f053eccb93613fda37992087bd9199da5e6797618d77098133fd5b05cd8288139e2e975cd2608003878cdaf020f51a0e5b7692780845561b31c61808e8a47c3462224d94f736e9a14e56acbf71b7f11bbdee38ddb846d6bd8f0ab4e4948c5434eaf9bf26529b7eb83671d3ce60a6d7a850dbe6801ec52a7b7a3e5a27bc675ba3c53377cfc372ebce02062f59f37003aa23ae35d4880e0e4b69f982fb1bac806c2f75ba29587f2815fd7783998c354d52b19e3fad9fbef444c48579288db0978116afc82ce54dacb9ed7e1bfd50938f22f85eecf3a4f426ae5feb15b72f022fb36ecce9314dad131429bfc9675f58ee000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000526f6f742d4341303030303030303300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000015853303030303030323000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000d21d3ce67c1069da049d5e5310e76b907e18eec80b337c4723e339573f4c664907db2f0832d03df5ea5f160a4af24100d71afac2e3ae75afa1228012a9a21616597df71eafcb65941470d1b40f5ef83a597e179fcb5b57c2ee17da3bc3769864cb47856767229d67328141fc9ab1df149e0c5c15aeb80bc58fc71be18966642d68308b506934b8ef779f78e4ddf30a0dcf93fcafbfa131a8839fd641949f47ee25ceecf814d55b0be6e5677c1effec6f29871ef29aa3ed9197b0d83852e050908031ef1abbb5afc8b3dd937a076ff6761ab362405c3f7d86a3b17a6170a659c16008950f7f5e06a5de3e5998895efa7deea060be9575668f78ab1907b3ba1b7d0001000100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";

    fn root_key_file() -> Vec<u8> {
        format!("; user-provided public root only\npki_root_sign_key_modulus = {}\n", ROOT_MODULUS_HEX).into_bytes()
    }

    fn ticket_body() -> [u8; crate::ticket::TICKET_SIGNED_DATA_SIZE] {
        let mut body = [0u8; crate::ticket::TICKET_SIGNED_DATA_SIZE];
        body[..26].copy_from_slice(b"Root-CA00000003-XS00000020");
        body[0x40..0x140].fill(0xa5);
        body[0x140] = 2;
        body[0x141] = 0;
        body[0x142..0x144].copy_from_slice(&2u16.to_le_bytes());
        body[0x144] = 0;
        body[0x145] = 0x0f;
        body[0x150..0x158].copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        let rights_id: [u8; 16] = core::array::from_fn(|i| (i + 1) as u8);
        body[0x160..0x170].copy_from_slice(&rights_id);
        body[0x170..0x174].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        body
    }

    fn signed_ticket() -> Vec<u8> {
        let mut bytes = vec![0u8; TicketSignatureType::Rsa2048Sha256.envelope_size() + crate::ticket::TICKET_SIGNED_DATA_SIZE];
        bytes[..4].copy_from_slice(&TicketSignatureType::Rsa2048Sha256.raw_value().to_le_bytes());
        let signature = decode_hex(TICKET_SIGNATURE_HEX);
        bytes[4..4 + signature.len()].copy_from_slice(&signature);
        bytes[TicketSignatureType::Rsa2048Sha256.envelope_size()..].copy_from_slice(&ticket_body());
        bytes
    }

    fn signed_certificate_chain() -> Vec<u8> {
        let mut body = vec![0u8; CERTIFICATE_RSA2048_BODY_SIZE];
        body[CERTIFICATE_ISSUER_OFFSET..CERTIFICATE_ISSUER_OFFSET + 4].copy_from_slice(b"Root");
        body[CERTIFICATE_KEY_TYPE_OFFSET..CERTIFICATE_KEY_TYPE_OFFSET + 4].copy_from_slice(&RSA2048_KEY_TYPE.to_be_bytes());
        body[CERTIFICATE_SUBJECT_OFFSET..CERTIFICATE_SUBJECT_OFFSET + 26]
            .copy_from_slice(b"Root-CA00000003-XS00000020");
        body[CERTIFICATE_ID_OFFSET..CERTIFICATE_ID_OFFSET + 4].copy_from_slice(&1u32.to_be_bytes());
        let modulus = decode_hex(LEAF_MODULUS_HEX);
        assert_eq!(modulus.len(), CERTIFICATE_RSA2048_MODULUS_SIZE);
        body[CERTIFICATE_PUBLIC_KEY_OFFSET..CERTIFICATE_PUBLIC_KEY_OFFSET + modulus.len()]
            .copy_from_slice(&modulus);
        let exponent_offset = CERTIFICATE_PUBLIC_KEY_OFFSET + modulus.len();
        body[exponent_offset..exponent_offset + 4].copy_from_slice(&RSA_PUBLIC_EXPONENT);

        let signature = decode_hex(CERT_SIGNATURE_HEX);
        assert_eq!(signature.len(), CERTIFICATE_RSA4096_MODULUS_SIZE);
        let mut record = vec![0u8; TicketSignatureType::Rsa4096Sha256.envelope_size() + body.len()];
        record[..4].copy_from_slice(&TicketSignatureType::Rsa4096Sha256.raw_value().to_be_bytes());
        record[4..4 + signature.len()].copy_from_slice(&signature);
        record[TicketSignatureType::Rsa4096Sha256.envelope_size()..].copy_from_slice(&body);
        record
    }

    #[test]
    fn parses_rsa2048_certificate_record_and_rejects_duplicates() {
        let bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&bytes).unwrap();
        assert_eq!(chain.len(), 1);
        assert_eq!(chain.certificates()[0].issuer(), "Root");
        assert_eq!(chain.certificates()[0].subject(), "Root-CA00000003-XS00000020");
        assert_eq!(chain.certificates()[0].certificate_id(), 1);
        assert_eq!(chain.certificates()[0].public_key_type(), CertificatePublicKeyType::Rsa2048);
        assert_eq!(chain.certificates()[0].exponent(), &RSA_PUBLIC_EXPONENT);

        let mut duplicate = bytes.clone();
        duplicate.extend_from_slice(&bytes);
        assert_eq!(
            parse_certificate_chain(&duplicate).err(),
            Some(TicketPkiError::DuplicateCertificateSubject)
        );
    }

    #[test]
    fn resolves_and_verifies_the_real_retail_ca_to_ticket_signer_chain() {
        let mut bytes = decode_hex(RETAIL_CA_CERTIFICATE_HEX);
        bytes.extend_from_slice(&decode_hex(RETAIL_XS_CERTIFICATE_HEX));

        let chain = parse_certificate_chain(&bytes).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain.certificates()[0].issuer(), "Root");
        assert_eq!(chain.certificates()[0].subject(), "CA00000003");
        assert_eq!(chain.certificates()[1].issuer(), "Root-CA00000003");
        assert_eq!(chain.certificates()[1].subject(), "XS00000020");

        // Nintendo's issuer string is the joined certificate identity.
        let ca = chain.find_identity("Root-CA00000003").unwrap();
        let signer = chain.find_identity("Root-CA00000003-XS00000020").unwrap();
        assert_eq!(ca, 0);
        assert_eq!(signer, 1);
        assert!(ticket_signer_subject_matches_title_key_type(
            chain.certificates()[signer].subject(),
            crate::ticket::TicketTitleKeyType::Aes128Cbc,
        ));

        // Validate both real production certificate signatures up to the
        // pinned retail ES Root public key. No caller-provided private material
        // or synthetic test root participates in this test.
        let root = resolve_pki_root_modulus(b"").unwrap();
        verify_certificate_path(signer, &chain, &root).unwrap();
    }

    #[test]
    fn authenticates_ticket_from_user_root_and_certificate_chain() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();

        let authenticated = authenticate_ticket(parsed_ticket, &chain, &root).unwrap();
        assert_eq!(authenticated.common_key_id(), 0x0f);
        assert_eq!(authenticated.ticket_id(), 0x1122_3344_5566_7788);
        assert_eq!(authenticated.account_id(), 0x1234_5678);
        assert_eq!(
            authenticated.rights_id(),
            &core::array::from_fn(|index| index as u8 + 1)
        );
        assert_eq!(authenticated.encrypted_common_title_key(), Some(&[0xa5; 16]));
    }

    #[test]
    fn isolates_ticket_signature_out_of_range_after_validating_the_real_signer_chain() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();

        let mut ticket_bytes = signed_ticket();
        let signed_body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();
        // Keep the signature type/body layout intact but make the RSA integer
        // greater than every 2048-bit modulus.
        ticket_bytes[4..signed_body_offset].fill(0xff);
        let parsed = crate::ticket::parse_ticket(&ticket_bytes).unwrap();

        assert!(matches!(
            verify_ticket_signature_with_chain(&parsed, &chain, &root),
            Err(TicketPkiError::TicketSignatureVerificationFailedDetailed {
                stage: RsaVerificationError::PublicOperationFailed(
                    crate::es_rsa::RsaPublicOperationError::SignatureOutOfRange,
                ),
                signature_type: 0x0001_0004,
                signature_len: 0x100,
                signer_modulus_len: 0x100,
                signed_body_offset: 0x140,
                signed_body_len: crate::ticket::TICKET_BODY_SIZE,
                ..
            })
        ));
    }

    #[test]
    fn rejects_tampered_signed_ticket_body_but_never_trusts_appended_sections() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();

        let mut tampered_metadata = signed_ticket();
        tampered_metadata[body_offset + 0x80] ^= 1;
        let parsed = crate::ticket::parse_ticket(&tampered_metadata).unwrap();
        assert!(matches!(
            authenticate_ticket(parsed, &chain, &root),
            Err(TicketPkiError::TicketSignatureVerificationFailedDetailed {
                stage: RsaVerificationError::DigestMismatch,
                signature_type: 0x0001_0004,
                signature_len: 0x100,
                signer_modulus_len: 0x100,
                signed_body_len: crate::ticket::TICKET_BODY_SIZE,
                ..
            })
        ));

        // Appended ticket sections follow the fixed 0x180-byte TicketBody_v2.
        // They are retained as opaque bytes but are not covered by its ES
        // signature, so mutating them must not be confused with body tampering.
        let mut ticket_with_sections = signed_ticket();
        let section_data = [0xde, 0xad, 0xbe, 0xef, 0x01, 0x02];
        ticket_with_sections.extend_from_slice(&section_data);
        let parsed = crate::ticket::parse_ticket(&ticket_with_sections).unwrap();
        assert_eq!(parsed.trailing_data(), &section_data);
        assert!(authenticate_ticket(parsed, &chain, &root).is_ok());

        *ticket_with_sections.last_mut().unwrap() ^= 0x80;
        let parsed = crate::ticket::parse_ticket(&ticket_with_sections).unwrap();
        assert_ne!(parsed.trailing_data(), &section_data);
        assert!(authenticate_ticket(parsed, &chain, &root).is_ok());

        let mut tampered_chain_bytes = signed_certificate_chain();
        tampered_chain_bytes[4] ^= 0x80;
        let tampered_chain = parse_certificate_chain(&tampered_chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let parsed = crate::ticket::parse_ticket(&ticket_bytes).unwrap();
        assert!(matches!(
            authenticate_ticket(parsed, &tampered_chain, &root),
            Err(TicketPkiError::CertificateSignatureVerificationFailedDetailed {
                certificate_id: 1,
                ..
            })
        ));
    }

    #[test]
    fn reports_certificate_signature_out_of_range_as_a_distinct_stage() {
        let root = resolve_pki_root_modulus(b"").unwrap();
        let mut chain_bytes = signed_certificate_chain();
        chain_bytes[4..4 + CERTIFICATE_RSA4096_MODULUS_SIZE].fill(0xff);
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();

        assert!(matches!(
            authenticate_ticket(ticket, &chain, &root),
            Err(TicketPkiError::CertificateSignatureVerificationFailedDetailed {
                certificate_id: 1,
                stage: RsaVerificationError::PublicOperationFailed(
                    crate::es_rsa::RsaPublicOperationError::SignatureOutOfRange,
                ),
                signature_type: 0x0001_0003,
                signature_len: CERTIFICATE_RSA4096_MODULUS_SIZE,
                issuer_modulus_len: CERTIFICATE_RSA4096_MODULUS_SIZE,
                ..
            })
        ));
    }

    #[test]
    fn authenticates_leaf_certificate_before_using_its_public_key_for_ticket_verification() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let mut chain_bytes = signed_certificate_chain();

        // Keep the leaf key structurally valid but alter its modulus. The
        // ticket signature would fail against this untrusted replacement key;
        // the correct first failure is the root-signed certificate check.
        let certificate_body_offset = TicketSignatureType::Rsa4096Sha256.envelope_size();
        chain_bytes[certificate_body_offset + CERTIFICATE_PUBLIC_KEY_OFFSET] ^= 0x01;
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();

        assert!(matches!(
            authenticate_ticket(parsed_ticket, &chain, &root),
            Err(TicketPkiError::CertificateSignatureVerificationFailedDetailed {
                certificate_id: 1,
                ..
            })
        ));
    }

    #[test]
    fn rejects_ticket_key_type_when_signer_certificate_class_does_not_match() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();

        let mut personalized_ticket_bytes = signed_ticket();
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();
        personalized_ticket_bytes[body_offset + 0x141] = 1;
        let parsed = crate::ticket::parse_ticket(&personalized_ticket_bytes).unwrap();

        assert_eq!(
            authenticate_ticket(parsed, &chain, &root).err(),
            Some(TicketPkiError::TicketSignerTypeMismatch)
        );
    }

    #[test]
    fn decrypts_authenticated_common_ticket_title_key_from_direct_and_derived_keys() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();

        let direct_key = core::array::from_fn::<u8, 16, _>(|index| index as u8);
        let direct_key_hex = direct_key.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let direct_file = format!("ticket_commonkey_0e = {direct_key_hex}\n");

        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();
        let authenticated = authenticate_ticket(parsed_ticket, &chain, &root).unwrap();
        let direct_title_key = crate::ticket_keys::decrypt_common_ticket_title_key(
            &authenticated,
            direct_file.as_bytes(),
        ).unwrap();
        let encrypted_title_key = [0xa5u8; 16];
        let expected_direct = crate::nca_crypto::aes128_decrypt_block(
            &direct_key,
            &encrypted_title_key,
        );
        assert_eq!(direct_title_key.as_bytes(), &expected_direct);

        // Re-authenticate a fresh ticket to test the source+master derivation
        // path. For common_key_id 0x0f, the master revision is 0x0e.
        let source = [0x52u8; 16];
        let master = [0x93u8; 16];
        let source_hex = source.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let master_hex = master.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let derived_file = format!(
            "titlekek_source = {source_hex}\nmaster_key_0e = {master_hex}\n"
        );

        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();
        let authenticated = authenticate_ticket(parsed_ticket, &chain, &root).unwrap();
        let derived_title_key = crate::ticket_keys::decrypt_common_ticket_title_key(
            &authenticated,
            derived_file.as_bytes(),
        ).unwrap();
        let expected_titlekek = crate::nca_crypto::aes128_decrypt_block(&master, &source);
        let expected_derived = crate::nca_crypto::aes128_decrypt_block(
            &expected_titlekek,
            &encrypted_title_key,
        );
        assert_eq!(derived_title_key.as_bytes(), &expected_derived);
    }

    #[test]
    fn common_ticket_title_key_resolver_rejects_missing_source_or_revision_key() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();
        let authenticated = authenticate_ticket(parsed_ticket, &chain, &root).unwrap();

        assert_eq!(
            crate::ticket_keys::decrypt_common_ticket_title_key(&authenticated, b"").err(),
            Some(crate::ticket_keys::TicketKeyError::MissingTicketCommonKey)
        );

        let source = [0x31u8; 16];
        let source_hex = source.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let missing_master = format!("ticket_commonkey_source={source_hex}\n");
        assert_eq!(
            crate::ticket_keys::decrypt_common_ticket_title_key(
                &authenticated,
                missing_master.as_bytes(),
            ).err(),
            Some(crate::ticket_keys::TicketKeyError::MissingMasterKey)
        );
    }

    #[test]
    fn nca_ticket_key_resolution_requires_exact_rights_id_before_decryption() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let ticket_bytes = signed_ticket();
        let parsed_ticket = crate::ticket::parse_ticket(&ticket_bytes).unwrap();
        let authenticated = authenticate_ticket(parsed_ticket, &chain, &root).unwrap();

        let direct_key: [u8; 16] = core::array::from_fn(|index| index as u8);
        let direct_key_hex = direct_key
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let key_file = format!("ticket_commonkey_0e = {direct_key_hex}\n");

        let matching_rights_id: [u8; 16] =
            core::array::from_fn(|index| (index + 1) as u8);
        let recovered = crate::nca_filesystem::resolve_authenticated_ticket_key(
            &authenticated,
            &matching_rights_id,
            key_file.as_bytes(),
        )
        .unwrap();
        let expected = crate::nca_crypto::aes128_decrypt_block(
            &direct_key,
            &[0xa5; 16],
        );
        assert_eq!(recovered.as_bytes(), &expected);

        // A mismatch is rejected before the resolver even looks for key material.
        assert_eq!(
            crate::nca_filesystem::resolve_authenticated_ticket_key(
                &authenticated,
                &[0x11; 16],
                b"",
            )
            .err(),
            Some(crate::nca_filesystem::NcaFilesystemOpenError::TicketRightsIdMismatch)
        );
    }

    #[test]
    fn root_modulus_key_name_is_case_insensitive() {
        let expected = decode_hex(ROOT_MODULUS_HEX);
        for key_name in [
            "pki_root_sign_key_modulus",
            "PKI_ROOT_SIGN_KEY_MODULUS",
            "Pki_Root_Sign_Key_Modulus",
        ] {
            let key_file = format!("{key_name} = {ROOT_MODULUS_HEX}\n");
            let root = parse_pki_root_modulus(key_file.as_bytes()).unwrap();
            assert_eq!(root.as_bytes().as_slice(), expected.as_slice());
        }
    }

    #[test]
    fn root_modulus_duplicate_detection_is_case_insensitive() {
        let duplicate = format!(
            "pki_root_sign_key_modulus={}\nPKI_ROOT_SIGN_KEY_MODULUS={}\n",
            ROOT_MODULUS_HEX,
            ROOT_MODULUS_HEX
        );
        assert_eq!(
            parse_pki_root_modulus(duplicate.as_bytes()).err(),
            Some(PkiRootKeyError::Duplicate)
        );
    }

    #[test]
    fn ordinary_prod_keys_use_the_embedded_retail_root_without_custom_entry() {
        // A standard key file has normal NCA material but no custom PKI root line.
        let ordinary_prod_keys = b"header_key = 0000000000000000000000000000000000000000000000000000000000000000\nmaster_key_00 = 00000000000000000000000000000000\n";
        let root = resolve_pki_root_modulus(ordinary_prod_keys).unwrap();
        assert_eq!(root.as_bytes(), &PRODUCTION_ROOT_SIGNING_MODULUS);
        assert_eq!(&root.as_bytes()[..8], &[0xf8, 0x24, 0x6c, 0x58, 0xba, 0xe7, 0x50, 0x03]);
        assert_eq!(&root.as_bytes()[504..], &[0xcf, 0xc4, 0x4e, 0x1f, 0x91, 0xcb, 0xd4, 0x95]);
    }

    #[test]
    fn prod_keys_cannot_replace_the_pinned_retail_trust_anchor() {
        let override_file = format!("pki_root_sign_key_modulus = {}\n", ROOT_MODULUS_HEX);
        assert_eq!(
            resolve_pki_root_modulus(override_file.as_bytes()).err(),
            Some(PkiRootKeyError::UntrustedOverride),
        );
    }

    #[test]
    fn root_modulus_parser_rejects_missing_duplicate_and_bad_material() {
        assert_eq!(parse_pki_root_modulus(b"header_key = 00\n").err(), Some(PkiRootKeyError::Missing));
        let duplicate = format!(
            "pki_root_sign_key_modulus={}\npki_root_sign_key_modulus={}\n",
            ROOT_MODULUS_HEX,
            ROOT_MODULUS_HEX
        );
        assert_eq!(parse_pki_root_modulus(duplicate.as_bytes()).err(), Some(PkiRootKeyError::Duplicate));
        assert_eq!(parse_pki_root_modulus(b"pki_root_sign_key_modulus=00\n").err(), Some(PkiRootKeyError::InvalidHex));
        assert!(abi_self_check());
    }
}
