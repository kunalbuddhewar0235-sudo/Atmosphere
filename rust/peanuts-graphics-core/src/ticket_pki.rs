//! Bounded ES certificate-chain parsing and RSA ticket authentication.
//!
//! The trust anchor is always supplied by the caller from its own key file.
//! No Nintendo public/private key material is embedded in this module. ECDSA
//! certificates and signatures fail closed until a Rust ECDSA verifier exists.

use crate::{
    es_rsa::{verify_rsa_pkcs1_sha1, verify_rsa_pkcs1_sha256},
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
}

/// Caller-supplied, public RSA-4096 root modulus. It is not a built-in trust
/// anchor and is not secret key material.
pub struct PkiRootModulus([u8; CERTIFICATE_RSA4096_MODULUS_SIZE]);

impl PkiRootModulus {
    pub fn as_bytes(&self) -> &[u8; CERTIFICATE_RSA4096_MODULUS_SIZE] {
        &self.0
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
                if name == b"pki_root_sign_key_modulus" {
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

    fn find_subject(&self, subject: &str) -> Option<usize> {
        self.certificates.iter().position(|certificate| certificate.subject == subject)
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

        if certificates.iter().any(|existing: &ParsedEsCertificate<'_>| existing.subject == subject) {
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

fn verify_es_signature(
    signature_type: TicketSignatureType,
    signature: &[u8],
    modulus: &[u8],
    message: &[u8],
) -> Result<(), TicketPkiError> {
    let verified = match signature_type {
        TicketSignatureType::Rsa2048Sha1 | TicketSignatureType::Rsa4096Sha1 => {
            verify_rsa_pkcs1_sha1(signature, modulus, message)
        }
        TicketSignatureType::Rsa2048Sha256 | TicketSignatureType::Rsa4096Sha256 => {
            verify_rsa_pkcs1_sha256(signature, modulus, message)
        }
        TicketSignatureType::EcdsaSha1 | TicketSignatureType::EcdsaSha256 => {
            return Err(TicketPkiError::UnsupportedEcdsaSignature)
        }
    };
    if verified {
        Ok(())
    } else {
        Err(TicketPkiError::SignatureVerificationFailed)
    }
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
    verify_es_signature(certificate.signature_type, certificate.signature, issuer_modulus, certificate.body)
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
    verify_es_signature(ticket.signature_type(), ticket.signature(), modulus, ticket.signed_ticket_body())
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

        let issuer_index = chain.find_subject(certificate.issuer)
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
            subject.ends_with("-XS00000020")
        }
        crate::ticket::TicketTitleKeyType::Rsa2048 => {
            subject.ends_with("-XS00000021")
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

/// Verify a parsed ticket using a certificate chain which terminates at the
/// user-supplied Root RSA-4096 modulus. The parsed ticket is consumed so callers
/// cannot accidentally keep using its untrusted wrapper after authentication.
/// Ticket and certificate ECDSA signatures are rejected until ECDSA support is
/// implemented.
pub fn authenticate_ticket<'a>(
    ticket: ParsedTicket<'a>,
    chain: &ParsedCertificateChain<'_>,
    root: &PkiRootModulus,
) -> Result<AuthenticatedTicket<'a>, TicketPkiError> {
    let issuer = decode_fixed_name(ticket.issuer())?;
    if issuer == CERTIFICATE_ROOT_ISSUER {
        // A ticket must be signed by the type-specific ES ticket certificate;
        // accepting a direct Root signature would bypass that policy binding.
        return Err(TicketPkiError::TicketSignerTypeMismatch);
    }

    let leaf_index = chain.find_subject(issuer)
        .ok_or(TicketPkiError::TicketIssuerNotFound)?;
    let leaf = &chain.certificates[leaf_index];
    if !ticket_signer_subject_matches_title_key_type(
        leaf.subject,
        ticket.title_key_type(),
    ) {
        return Err(TicketPkiError::TicketSignerTypeMismatch);
    }
    verify_ticket_signature(&ticket, leaf.modulus)?;
    verify_certificate_path(leaf_index, chain, root)?;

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

    const ROOT_MODULUS_HEX: &str = "a38ffdf02a6f1a79d6c943333d8b516322a1ac1620d111ac6425d3e7055a726b2fc378732d73a1f7c415d30afd4202dd738a0e748be1001c0c74cadb04bae221c999b011ec528c1c3bed92275cdb7e785c6f83fe175c03c919c68f9bf0715a5c78363947476c83434e829cdebf253a1eff809fa1c7f382a840ab6586472cd2274d9a02987f0f1db7307bf8728c14f0d809ae22a2598ff4ae2ef19d4db292a24bd4adff3f7a68efca9553f580206e89520af9acfc2faf9244252c10d05635d01e67ae0f0f97055506dcda68c011e2e488eaf9f60bd24955161bd0945c1f70725fae31ff45935208cef92bd42368f818fd62b27b2a7226e65b38878ce7d284a8f4ffbb7f62d1d0c7a51b2fa743bc82df1d4263578408d965b026d56116b1fdc286c1196e44e4f30bf615f40e29689fdfcf125a5b50ef52acf3c75c5d1f1fa5b48ce3f8df5936c572bf76604064ae25ae0a4f031cb8af23952faebf58a90a21e052c4edc422362d0bce30e89c23660576a7cb1cb9b3238e9b40882d3db0203428f319c021e8f3860d50e87651e5a0dbdffd06e068fd95ab6200efb991df358564a90b5e0ed1845ac162c3a4602fa8b7f770eeda7e61c1e0abe328b52e0179bc1ea72fa010e12e2fd2b7a002e1895cdf2e7c7fb48dcdf9cda19b947340bad730832484958ccf27096f6505cbeb1b4e5ee602998b67d5a6d66b02f9081cd0dc3ca77b";
    const LEAF_MODULUS_HEX: &str = "ab4a18e3c7b21f8efd5b244998724a478eb02f5c7b7486f1249b85a9862853e6efd95c4447306663398a63103c7738fcfb7b115fb63c1d45ff510886c58894304ed3ac8882941dbbeb3f0c460766755e1d17179befa0935d98b669d065d32b9d7ecec4b6264933beb0e78b695ff2c18b43675965303b89329901278c7fe89ae967da6dc6280150b23c911a61c64e9dadc3496d2d5e86d9789527805645e93db5082ba67ff9630662435efba2c1b22cc98d7f21282d8c7e685b87d05cee8f9ac2932e45267473ef6fbe31ba149f8301d0d55203426bcfc7324ca21d025e7ec9397ed77cddcca27bed9ae82f4e7bdd5700ae058fce3940cc376d0453d6eea1a36f";
    const CERT_SIGNATURE_HEX: &str = "6396666a2445445c9154bcac31b8ab73327cad23a724c69dfeaa10ed5de08ceeb2d554c7f296316a9323ad72495f0498a0557d776ce4a1a6616171e9e5dba878717e978e7504b42c142934f30ef36606aff538e23386c40bee03b27d24e4646f6e1740c51a5ab8ea53df56d844a2f21455d3ab3df2f54339e9362e4b931c21781e0f3801807b3288492cd7c3a94ad4ce8abfa85d8588cdd74331aab51bca2d8a3732f14f26b1c208c5e8c709d7115a730b0c9a75593955e23e3ed64db6f0bb43c54f0388df62e1fbdd06156ee256e042502b7a64f900c7506915d5bd06562ae4813830c607516516bf2eac7eefb6280803ed0e7fbc58b2eb80e1f5d82898ced2891163e7608d8a4833fca54ab521e53845103eebaba74684786dd8f483af9e6c21efe9f8b56fb0f38cc9cc70f735278bad5a1df28ede543efd32e445f9f86aa80d4c93e69eb853579e561d02e9216e710b26666a0941405c699740b7a46b0e9e0005501fa5cc72a9a407e55704e3794a898466f1bc7548933662f258a5bc80db51fafaeeaad7f7ee376ee397e2a715ea613efd8ed548513b1f72c083b2281ffeaec1f9b2f270536b1e5a9bc0dae131404fe756a9d72a53e9316916ca26099664a9ec6996b73964d6887d71b965f42462962aa52c8da5e3597af6c56255828d8d685bbd6503f3cc2cfe3ae300f49bb1118dd5b73c30bbf926706b87603d005cd1";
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
        bytes[..4].copy_from_slice(&TicketSignatureType::Rsa2048Sha256.raw_value().to_be_bytes());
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
    fn rejects_tampered_signed_ticket_body_but_never_trusts_appended_sections() {
        let root_file = root_key_file();
        let root = parse_pki_root_modulus(&root_file).unwrap();
        let chain_bytes = signed_certificate_chain();
        let chain = parse_certificate_chain(&chain_bytes).unwrap();
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();

        let mut tampered_metadata = signed_ticket();
        tampered_metadata[body_offset + 0x80] ^= 1;
        let parsed = crate::ticket::parse_ticket(&tampered_metadata).unwrap();
        assert_eq!(
            authenticate_ticket(parsed, &chain, &root).err(),
            Some(TicketPkiError::SignatureVerificationFailed)
        );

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
        assert_eq!(
            authenticate_ticket(parsed, &tampered_chain, &root).err(),
            Some(TicketPkiError::SignatureVerificationFailed)
        );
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
