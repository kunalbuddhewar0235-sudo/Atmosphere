//! Bounded Nintendo Switch ES certificate parsing and Root-anchored chain validation.
//!
//! Certificate records are stored as SignatureBlock || CertificateBody. This
//! parser retains signed bodies as borrowed slices and bounds the chain length.
//! The Root public key is supplied by the caller; no console trust anchor is
//! embedded in this crate.

use purecrypto::ec::binary::{BinaryCurveId, BinaryPublicKey, BinarySignature};
use purecrypto::hash::{Sha1 as PureSha1, Sha256 as PureSha256};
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
    Ecdsa233(BinaryPublicKey),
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
    /// The certificate ECDSA point is invalid or outside the sect233r1 subgroup.
    InvalidEcdsaPublicKey,
    /// The same issuer/subject certificate identity appears more than once.
    DuplicateCertificate,
    /// No supplied certificate signs this certificate and it is not Root-signed.
    MissingIssuer,
    /// A certificate signature did not verify against its issuer key.
    SignatureVerificationFailed,
    /// The issuer public-key type is incompatible with the signature algorithm.
    IssuerKeyTypeMismatch,
    /// A signature uses ECDSA, which this verifier does not yet implement.
    UnsupportedSignatureAlgorithm,
    /// A ticket issuer did not exactly match a certificate identity.
    TicketIssuerNotFound,
    /// The ticket issuer certificate does not contain an RSA signing key.
    TicketIssuerKeyUnsupported,
    /// A bounded allocation failed.
    AllocationFailed,
}


/// ES trust-anchor kind for the built-in public Root moduli.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EsRootTrustAnchorKind {
    /// Retail ES Root public key.
    Retail,
    /// Development/debug ES Root public key.
    Development,
    /// An explicitly supplied 4096-bit RSA modulus.
    Custom,
}

/// An explicit ES Root public key used to anchor certificate-chain validation.
///
/// The built-in retail and development moduli are public verification keys
/// documented by the nstool key table. No private key material is embedded.
pub struct EsRootTrustAnchor {
    kind: EsRootTrustAnchorKind,
    public_key: PublicKey,
}

impl EsRootTrustAnchor {
    /// Builds the retail ES Root trust anchor.
    pub fn retail() -> Result<Self, EsCertificateError> {
        Self::from_hex_modulus(EsRootTrustAnchorKind::Retail, RETAIL_ES_ROOT_MODULUS_HEX)
    }

    /// Builds the development/debug ES Root trust anchor.
    pub fn development() -> Result<Self, EsCertificateError> {
        Self::from_hex_modulus(EsRootTrustAnchorKind::Development, DEVELOPMENT_ES_ROOT_MODULUS_HEX)
    }

    /// Builds a caller-provided custom 4096-bit RSA Root key.
    ///
    /// The modulus is public key material. The public exponent is ES RSA exponent 65537.
    /// Callers remain responsible for choosing a trusted key.
    pub fn from_modulus(modulus: &[u8]) -> Result<Self, EsCertificateError> {
        let public_key = rsa_public_key_from_modulus(modulus)?;
        Ok(Self {
            kind: EsRootTrustAnchorKind::Custom,
            public_key,
        })
    }

    fn from_hex_modulus(
        kind: EsRootTrustAnchorKind,
        hex_modulus: &str,
    ) -> Result<Self, EsCertificateError> {
        let modulus = BoxedUint::from_str_radix_vartime(hex_modulus, 16)
            .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
        let exponent = BoxedUint::from_be_slice(&[0x01, 0x00, 0x01], 24)
            .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
        let public_key = PublicKey::new(modulus, exponent)
            .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
        Ok(Self { kind, public_key })
    }

    /// Returns which trust-anchor profile was selected.
    pub const fn kind(&self) -> EsRootTrustAnchorKind {
        self.kind
    }

    /// Borrows the RSA Root key for ES certificate verification.
    pub const fn public_key(&self) -> &PublicKey {
        &self.public_key
    }
}

fn rsa_public_key_from_modulus(modulus: &[u8]) -> Result<PublicKey, EsCertificateError> {
    if modulus.len() != RSA4096_MODULUS_BYTES
        || modulus.first().is_none_or(|byte| byte & 0x80 == 0)
        || modulus.last().is_none_or(|byte| byte & 1 == 0)
    {
        return Err(EsCertificateError::InvalidRsaPublicKey);
    }

    let n = BoxedUint::from_be_slice(modulus, 4096)
        .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
    let e = BoxedUint::from_be_slice(&[0x01, 0x00, 0x01], 24)
        .map_err(|_| EsCertificateError::InvalidRsaPublicKey)?;
    PublicKey::new(n, e).map_err(|_| EsCertificateError::InvalidRsaPublicKey)
}

/// Retail ES Root modulus (RSA-4096, public exponent 65537).
/// Sourced from nstool's kProdBroadOnRsaKeyAndCert table.
const RETAIL_ES_ROOT_MODULUS_HEX: &str = "F8246C58BAE7500301FBB7C2EBE0010571DA922378F0514EC0031DD0D21ED3D07EFC852069B5DE9BB951A8BC90A244926D379295AE9436AAA6A302510C7B1DEDD5FB20869D7F3016F6BE65D383A16DB3321B95351890B17002937EE193F57E99A2474E9D3824C7AEE38541F567E7518C7A0E38E7EBAF41191BCFF17B42A6B4EDE6CE8DE7318F7F5204B3990E226745AFD485B24493008B08C7F6B7E56B02B3E8FE0C9D859CB8B68223B8AB27EE5F6538078B2DB91E2A153E85818072A23B6DD93281054F6FB0F6F5AD283ECA0B7AF35455E03DA7B68326F3EC834AF314048AC6DF20D28508673CAB62A2C7BC131A533E0B66806B1C30664B372331BDC4B0CAD8D11EE7BBD9285548AAEC1F66E821B3C8A0476900C5E688E80CCE3C61D69CBBA137C6604F7A72DD8C7B3E3D51290DAA6A597B081F9D3633A3467A356109ACA7DD7D2E2FB2C1AEB8E20F4892D8B9F8B46F4E3C11F4F47D8B757DFEFEA3899C33595C5EFDEBCBABE8413E3A9A803C69356EB2B2AD5CC4C858455EF5F7B30644B47C64068CDF809F76025A2DB446E03D7CF62F34E702457B02A4CF5D9DD53CA53A7CA629788C67CA08BFECCA43A957AD16C94E1CD875CA107DCE7E0118F0DF6BFEE51DDBD991C26E60CD4858AA592C820075F29F526C917C6FE5403EA7D4A50CEC3B7384DE886E82D2EB4D4E42B5F2B149A81EA7CE7144DC2994CFC44E1F91CBD495";

/// Development ES Root modulus (RSA-4096, public exponent 65537).
/// Sourced from nstool's kDevBroadOnRsaKeyAndCert table.
const DEVELOPMENT_ES_ROOT_MODULUS_HEX: &str = "D01FE100D43556B24B56DAE971B5A5D384B93003BE1BBF28A2305B060645467D5B0251D2561A274F9E9F9CEC646150AB3D2AE3366866ACA4BAE81AE3D79AA6B04A8BCBA7E6FB648945EBDFDB85BA091FD7D114B5A3A780E3A22E6ECD87B5A4C6F910E4032208814B0CEEA1A17DF739695F617EF63528DB949637A056037F7B32413895C0A8F1982E1565E38EEDC22E590EE2677B8609F48C2E303FBC405CAC18042F822084E4936803DA7F41349248562B8EE12F78F803246330BC7BE7EE724AF458A472E7AB46A1A7C10C2F18FA07C3DDD89806A11C9CC130B247A33C8D47DE67F29E5577B11C43493D5BBA7634A7E4E71531B7DF5981FE24A114554CBD8F005CE1DB35085CCFC77806B6DE254068A26CB5492D4580438FE1E5A9ED75C5ED451DCE789439CCC3BA28A2312A1B8719EF0F73B713950C02591A7462A607F37C0AA7A18FA943A36D752A5F4192F0136100AA9CB41BBE14BEB1F9FC692FDFA09446DE5A9DDE2CA5F68C1C0C21429287CB2DAAA3D263752F73E09FAF4479D2817429F69800AFDE6B592DC19882BDF581CCABF2CB91029EF35C4CFDBBFF49C1FA1B2FE31DE7A560ECB47EBCFE32425B956F81B69917487E3B789151DB2E78B1FD2EBE7E626B3EA165B4FB00CCB751AF507329C4A3939EA6DD9C50A0E7386B0145796B41AF61F78555944F3BC22DC3BD0D00F8798A42B1AAA08320659AC7395AB4F329";

/// Public-key type exposed by a validated ticket-issuer certificate.
#[derive(Clone, Copy)]
pub enum EsTicketSigningKey<'a> {
    /// RSA public key for an RSA-signed ticket.
    Rsa(&'a PublicKey),
    /// sect233r1 binary-field ECDSA public key.
    Ecdsa233(&'a BinaryPublicKey),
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
                2 => {
                    let body_len = CERTIFICATE_HEADER_BYTES + ECDSA_CERT_PUBLIC_KEY_BYTES;
                    let body_end = body_start.checked_add(body_len)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let body = source.get(body_start..body_end)
                        .ok_or(EsCertificateError::InvalidCertificateBody)?;
                    let x_start = CERTIFICATE_HEADER_BYTES;
                    let x_end = x_start + 0x1e;
                    let y_end = x_end + 0x1e;
                    let mut sec1 = Vec::new();
                    sec1.try_reserve_exact(1 + 0x1e + 0x1e)
                        .map_err(|_| EsCertificateError::AllocationFailed)?;
                    sec1.push(0x04);
                    sec1.extend_from_slice(&body[x_start..x_end]);
                    sec1.extend_from_slice(&body[x_end..y_end]);
                    let public_key = BinaryPublicKey::from_sec1(BinaryCurveId::Sect233r1, &sec1)
                        .map_err(|_| EsCertificateError::InvalidEcdsaPublicKey)?;
                    (
                        EsCertificatePublicKeyType::Ecdsa233,
                        body_len,
                        CertificatePublicKey::Ecdsa233(public_key),
                    )
                },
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
                    verify_es_signature(
                        EsTicketSigningKey::Rsa(root_public_key),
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
                    | CertificatePublicKey::Rsa2048(key) => EsTicketSigningKey::Rsa(key),
                    CertificatePublicKey::Ecdsa233(key) => EsTicketSigningKey::Ecdsa233(key),
                };
                verify_es_signature(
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

    /// Verifies the chain against an explicit built-in or caller-provided ES Root anchor.
    pub fn verify_with_trust_anchor(
        &self,
        trust_anchor: &EsRootTrustAnchor,
    ) -> Result<(), EsCertificateError> {
        self.verify(trust_anchor.public_key())
    }

    /// Resolves a ticket issuer identity to its RSA or ECDSA signing key.
    ///
    /// Call the chain verifier successfully before using the returned key.
    pub fn ticket_verification_key(
        &self,
        ticket_issuer: &[u8],
    ) -> Result<EsTicketSigningKey<'_>, EsCertificateError> {
        let ticket_issuer = core::str::from_utf8(ticket_issuer)
            .map_err(|_| EsCertificateError::InvalidCertificateName)?;
        let certificate = self
            .certificates
            .iter()
            .find(|certificate| certificate.identity == ticket_issuer)
            .ok_or(EsCertificateError::TicketIssuerNotFound)?;

        match &certificate.public_key {
            CertificatePublicKey::Rsa4096(key)
            | CertificatePublicKey::Rsa2048(key) => Ok(EsTicketSigningKey::Rsa(key)),
            CertificatePublicKey::Ecdsa233(key) => Ok(EsTicketSigningKey::Ecdsa233(key)),
        }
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
            CertificatePublicKey::Ecdsa233(_) => {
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

fn verify_es_signature(
    public_key: EsTicketSigningKey<'_>,
    signature_type: EsCertificateSignatureType,
    signed_body: &[u8],
    signature: &[u8],
) -> Result<(), EsCertificateError> {
    match (public_key, signature_type) {
        (EsTicketSigningKey::Rsa(key), sig_type) if sig_type.is_rsa() => {
            let verified = if sig_type.uses_sha1() {
                let digest = Sha1::digest(signed_body);
                key.verify(Pkcs1v15Sign::new::<Sha1>(), &digest, signature)
            } else {
                let digest = Sha256::digest(signed_body);
                key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, signature)
            };
            verified.map_err(|_| EsCertificateError::SignatureVerificationFailed)
        }
        (EsTicketSigningKey::Ecdsa233(key), EsCertificateSignatureType::Ecdsa233Sha1) => {
            verify_ecdsa233_sha1(key, signed_body, signature)
        }
        (EsTicketSigningKey::Ecdsa233(key), EsCertificateSignatureType::Ecdsa233Sha256) => {
            verify_ecdsa233_sha256(key, signed_body, signature)
        }
        _ => Err(EsCertificateError::IssuerKeyTypeMismatch),
    }
}

fn verify_ecdsa233_sha1(
    public_key: &BinaryPublicKey,
    message: &[u8],
    signature: &[u8],
) -> Result<(), EsCertificateError> {
    let signature = BinarySignature::from_bytes(BinaryCurveId::Sect233r1, signature)
        .map_err(|_| EsCertificateError::SignatureVerificationFailed)?;
    public_key
        .verify::<PureSha1>(message, &signature)
        .map_err(|_| EsCertificateError::SignatureVerificationFailed)
}

fn verify_ecdsa233_sha256(
    public_key: &BinaryPublicKey,
    message: &[u8],
    signature: &[u8],
) -> Result<(), EsCertificateError> {
    let signature = BinarySignature::from_bytes(BinaryCurveId::Sect233r1, signature)
        .map_err(|_| EsCertificateError::SignatureVerificationFailed)?;
    public_key
        .verify::<PureSha256>(message, &signature)
        .map_err(|_| EsCertificateError::SignatureVerificationFailed)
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
    fn verifies_binary_sect233r1_ecdsa_sha1_and_sha256() {
        use purecrypto::ec::binary::BinaryPrivateKey;

        let private_key = match BinaryPrivateKey::from_bytes(BinaryCurveId::Sect233r1, &[1]) {
            Ok(key) => key,
            Err(error) => panic!("sect233r1 private test scalar rejected: {error:?}"),
        };
        let public_key = private_key.public_key();

        let message = b"Switch ES sect233r1 ECDSA signature fixture";
        let sha1_signature = match private_key.sign::<PureSha1>(message) {
            Ok(signature) => signature,
            Err(error) => panic!("sect233r1 SHA-1 signature failed: {error:?}"),
        };
        assert!(verify_ecdsa233_sha1(&public_key, message, &sha1_signature.to_bytes()).is_ok());

        let sha256_signature = match private_key.sign::<PureSha256>(message) {
            Ok(signature) => signature,
            Err(error) => panic!("sect233r1 SHA-256 signature failed: {error:?}"),
        };
        let mut raw = sha256_signature.to_bytes();
        assert!(verify_ecdsa233_sha256(&public_key, message, &raw).is_ok());
        if let Some(last) = raw.last_mut() {
            *last ^= 1;
        }
        assert_eq!(
            verify_ecdsa233_sha256(&public_key, message, &raw),
            Err(EsCertificateError::SignatureVerificationFailed)
        );
    }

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
    fn builds_retail_and_development_es_root_public_keys() {
        let retail = EsRootTrustAnchor::retail();
        assert!(retail.is_ok());
        let retail = match retail {
            Ok(anchor) => anchor,
            Err(error) => panic!("retail ES Root rejected: {error:?}"),
        };
        assert_eq!(retail.kind(), EsRootTrustAnchorKind::Retail);

        let development = EsRootTrustAnchor::development();
        assert!(development.is_ok());
        let development = match development {
            Ok(anchor) => anchor,
            Err(error) => panic!("development ES Root rejected: {error:?}"),
        };
        assert_eq!(development.kind(), EsRootTrustAnchorKind::Development);
    }

    #[test]
    fn rejects_invalid_custom_es_root_modulus_lengths_and_values() {
        assert_eq!(
            EsRootTrustAnchor::from_modulus(&[0xff; 511]).err(),
            Some(EsCertificateError::InvalidRsaPublicKey)
        );
        assert_eq!(
            EsRootTrustAnchor::from_modulus(&[0u8; 512]).err(),
            Some(EsCertificateError::InvalidRsaPublicKey)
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
