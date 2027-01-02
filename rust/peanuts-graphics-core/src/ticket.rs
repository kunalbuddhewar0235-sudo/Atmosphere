//! Bounded structural parser for Switch ES ticket files.
//!
//! Parsed ticket fields are untrusted metadata. This module does not verify
//! ticket signatures or certificate chains, decrypt common title keys, unwrap
//! personalized RSA title-key blocks, derive titlekeks, or authorize NCA access.
//! Callers must not treat ParsedTicket as an authenticated ticket capability.

/// Fixed TicketBody_v2 body size. The ES signature covers exactly these
/// bytes after the signature envelope.
pub const TICKET_BODY_SIZE: usize = 0x180;
/// Alias retained for callers which refer to the signed ticket body.
pub const TICKET_SIGNED_DATA_SIZE: usize = TICKET_BODY_SIZE;
pub const TICKET_ISSUER_SIZE: usize = 0x40;
pub const TICKET_TITLE_KEY_BLOCK_SIZE: usize = 0x100;
pub const TICKET_COMMON_TITLE_KEY_SIZE: usize = 0x10;
pub const TICKET_FORMAT_VERSION: u8 = 2;
pub const MAXIMUM_TICKET_FILE_SIZE: usize = 1024 * 1024;

// Switch .tik SignatureBlock type is a little-endian u32. Multibyte fields
// inside TicketBody_v2 are also little-endian. Concatenated .cert records use
// a separate big-endian SignatureBlock format handled by ticket_pki.rs.
const ISSUER_OFFSET: usize = 0x000;
const TITLE_KEY_BLOCK_OFFSET: usize = 0x040;
const FORMAT_VERSION_OFFSET: usize = 0x140;
const TITLE_KEY_TYPE_OFFSET: usize = 0x141;
const TICKET_VERSION_OFFSET: usize = 0x142;
const LICENSE_TYPE_OFFSET: usize = 0x144;
const COMMON_KEY_ID_OFFSET: usize = 0x145;
const PROPERTIES_OFFSET: usize = 0x146;
const RESERVED_OFFSET: usize = 0x148;
const TICKET_ID_OFFSET: usize = 0x150;
const DEVICE_ID_OFFSET: usize = 0x158;
const RIGHTS_ID_OFFSET: usize = 0x160;
const ACCOUNT_ID_OFFSET: usize = 0x170;
const SECTION_TOTAL_SIZE_OFFSET: usize = 0x174;
const SECTION_HEADER_OFFSET_OFFSET: usize = 0x178;
const SECTION_COUNT_OFFSET: usize = 0x17c;
const SECTION_ENTRY_SIZE_OFFSET: usize = 0x17e;

const SIGNATURE_TYPE_SIZE: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketSignatureType {
    Rsa4096Sha1,
    Rsa2048Sha1,
    EcdsaSha1,
    Rsa4096Sha256,
    Rsa2048Sha256,
    EcdsaSha256,
}

impl TicketSignatureType {
    pub const fn from_raw(value: u32) -> Option<Self> {
        match value {
            0x0001_0000 => Some(Self::Rsa4096Sha1),
            0x0001_0001 => Some(Self::Rsa2048Sha1),
            0x0001_0002 => Some(Self::EcdsaSha1),
            0x0001_0003 => Some(Self::Rsa4096Sha256),
            0x0001_0004 => Some(Self::Rsa2048Sha256),
            0x0001_0005 => Some(Self::EcdsaSha256),
            _ => None,
        }
    }

    pub const fn raw_value(self) -> u32 {
        match self {
            Self::Rsa4096Sha1 => 0x0001_0000,
            Self::Rsa2048Sha1 => 0x0001_0001,
            Self::EcdsaSha1 => 0x0001_0002,
            Self::Rsa4096Sha256 => 0x0001_0003,
            Self::Rsa2048Sha256 => 0x0001_0004,
            Self::EcdsaSha256 => 0x0001_0005,
        }
    }

    pub const fn signature_size(self) -> usize {
        match self {
            Self::Rsa4096Sha1 | Self::Rsa4096Sha256 => 0x200,
            Self::Rsa2048Sha1 | Self::Rsa2048Sha256 => 0x100,
            Self::EcdsaSha1 | Self::EcdsaSha256 => 0x3c,
        }
    }

    pub const fn padding_size(self) -> usize {
        match self {
            Self::Rsa4096Sha1
            | Self::Rsa2048Sha1
            | Self::Rsa4096Sha256
            | Self::Rsa2048Sha256 => 0x3c,
            Self::EcdsaSha1 | Self::EcdsaSha256 => 0x40,
        }
    }

    pub const fn envelope_size(self) -> usize {
        SIGNATURE_TYPE_SIZE + self.signature_size() + self.padding_size()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketTitleKeyType {
    Aes128Cbc,
    Rsa2048,
}

impl TicketTitleKeyType {
    fn from_raw(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Aes128Cbc),
            1 => Some(Self::Rsa2048),
            _ => None,
        }
    }

    pub const fn raw_value(self) -> u8 {
        match self {
            Self::Aes128Cbc => 0,
            Self::Rsa2048 => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketParseError {
    InputTooSmall,
    InputTooLarge,
    UnsupportedSignatureType(u32),
    TruncatedSignatureEnvelope,
    TruncatedTicketBody,
    InvalidSectionHeaderOffset,
    UnexpectedTicketSize,
    UnsupportedFormatVersion(u8),
    UnsupportedTitleKeyType(u8),
}

/// An immutable, untrusted view of a Switch ticket.
///
/// A ParsedTicket only proves that the recognized envelope and bounded ticket
/// body have a supported structural layout. It is not evidence that the
/// signature, issuer certificate, title-key block or ticket rights are valid.
pub struct ParsedTicket<'a> {
    bytes: &'a [u8],
    signature_type: TicketSignatureType,
    title_key_type: TicketTitleKeyType,
    signature_body_offset: usize,
    signed_body_end_offset: usize,
}

impl<'a> ParsedTicket<'a> {
    /// Known metadata prefix. The complete signed bytes are exposed
    /// separately by signed_ticket_body().
    fn body(&self) -> &'a [u8] {
        &self.bytes[self.signature_body_offset..self.signature_body_offset + TICKET_BODY_SIZE]
    }

    fn body_array<const N: usize>(&self, offset: usize) -> &'a [u8; N] {
        let bytes = &self.body()[offset..offset + N];
        // SAFETY: parse_ticket validates the complete fixed-size body before
        // constructing ParsedTicket. The range above is in that body and is
        // exactly N bytes; arrays of u8 have alignment 1.
        unsafe { &*bytes.as_ptr().cast::<[u8; N]>() }
    }

    pub const fn signature_type(&self) -> TicketSignatureType {
        self.signature_type
    }

    pub const fn signature_body_offset(&self) -> usize {
        self.signature_body_offset
    }

    /// Returns the signature bytes only. No cryptographic verification occurs.
    pub fn signature(&self) -> &'a [u8] {
        let start = SIGNATURE_TYPE_SIZE;
        &self.bytes[start..start + self.signature_type.signature_size()]
    }

    /// Returns the alignment bytes between the signature and ticket body.
    pub fn signature_padding(&self) -> &'a [u8] {
        let start = SIGNATURE_TYPE_SIZE + self.signature_type.signature_size();
        &self.bytes[start..self.signature_body_offset]
    }

    /// Returns the complete signed ticket-data region. It contains at least
    /// the fixed 0x180-byte ticket body and ends at the declared absolute
    /// section-header offset when that offset is present.
    pub fn signed_ticket_body(&self) -> &'a [u8] {
        &self.bytes[self.signature_body_offset..self.signed_body_end_offset]
    }

    pub fn issuer(&self) -> &'a [u8; TICKET_ISSUER_SIZE] {
        self.body_array::<TICKET_ISSUER_SIZE>(ISSUER_OFFSET)
    }

    pub fn format_version(&self) -> u8 {
        self.body()[FORMAT_VERSION_OFFSET]
    }

    pub fn ticket_version(&self) -> u16 {
        read_u16_le(self.body(), TICKET_VERSION_OFFSET)
    }

    pub fn title_key_type(&self) -> TicketTitleKeyType {
        self.title_key_type
    }

    pub fn license_type(&self) -> u8 {
        self.body()[LICENSE_TYPE_OFFSET]
    }

    /// Common-key selector from TicketBody_v2. This is not a master-key
    /// revision or proof of the title-key decryption key.
    pub fn common_key_id(&self) -> u8 {
        self.body()[COMMON_KEY_ID_OFFSET]
    }

    pub fn properties(&self) -> u16 {
        read_u16_le(self.body(), PROPERTIES_OFFSET)
    }

    pub fn reserved_fields(&self) -> &'a [u8; 8] {
        self.body_array::<8>(RESERVED_OFFSET)
    }

    pub fn ticket_id(&self) -> u64 {
        read_u64_le(self.body(), TICKET_ID_OFFSET)
    }

    pub fn device_id(&self) -> u64 {
        read_u64_le(self.body(), DEVICE_ID_OFFSET)
    }

    pub fn rights_id(&self) -> &'a [u8; 16] {
        self.body_array::<16>(RIGHTS_ID_OFFSET)
    }

    pub fn account_id(&self) -> u32 {
        read_u32_le(self.body(), ACCOUNT_ID_OFFSET)
    }

    pub fn section_total_size(&self) -> u32 {
        read_u32_le(self.body(), SECTION_TOTAL_SIZE_OFFSET)
    }

    pub fn section_header_offset(&self) -> u32 {
        read_u32_le(self.body(), SECTION_HEADER_OFFSET_OFFSET)
    }

    pub fn section_count(&self) -> u16 {
        read_u16_le(self.body(), SECTION_COUNT_OFFSET)
    }

    pub fn section_entry_size(&self) -> u16 {
        read_u16_le(self.body(), SECTION_ENTRY_SIZE_OFFSET)
    }

    /// Appended ticket section bytes begin at the declared absolute
    /// section-header offset. They are outside the ES ticket signature and
    /// remain untrusted until their own section-specific checks are complete.
    pub fn trailing_data(&self) -> &'a [u8] {
        &self.bytes[self.signed_body_end_offset..]
    }

    /// Returns the complete encrypted title-key block without interpreting it.
    pub fn encrypted_title_key_block(&self) -> &'a [u8; TICKET_TITLE_KEY_BLOCK_SIZE] {
        self.body_array::<TICKET_TITLE_KEY_BLOCK_SIZE>(TITLE_KEY_BLOCK_OFFSET)
    }

    /// Returns the 16-byte encrypted title key for a common ticket only.
    /// The returned bytes remain untrusted until the ticket signature is verified.
    pub fn encrypted_common_title_key(&self) -> Option<&'a [u8; TICKET_COMMON_TITLE_KEY_SIZE]> {
        if self.title_key_type() != TicketTitleKeyType::Aes128Cbc {
            return None;
        }
        self.encrypted_title_key_block()[..TICKET_COMMON_TITLE_KEY_SIZE]
            .try_into()
            .ok()
    }

    /// Returns the complete RSA-OAEP-SHA256 encrypted title-key block for an
    /// RSA2048 ticket. It cannot be unwrapped by this parser.
    pub fn personalized_title_key_ciphertext(
        &self,
    ) -> Option<&'a [u8; TICKET_TITLE_KEY_BLOCK_SIZE]> {
        (self.title_key_type() == TicketTitleKeyType::Rsa2048)
            .then(|| self.encrypted_title_key_block())
    }
}

fn read_u16_le(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32_le(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64_le(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

/// Parse a bounded Switch ES ticket without authenticating it.
///
/// The parser recognizes the documented RSA and ECDSA signature envelopes,
/// checks their aligned body offset, requires the complete 0x180-byte
/// TicketBody_v2, and validates its fields. Appended ticket section bytes are
/// retained as opaque untrusted data and are not covered by the ES signature.
pub fn parse_ticket(bytes: &[u8]) -> Result<ParsedTicket<'_>, TicketParseError> {
    if bytes.len() < SIGNATURE_TYPE_SIZE {
        return Err(TicketParseError::InputTooSmall);
    }
    if bytes.len() > MAXIMUM_TICKET_FILE_SIZE {
        return Err(TicketParseError::InputTooLarge);
    }

    // NSP ticket (.tik) files store the ES SignatureBlock identifier as LE u32.
    // Do not reuse the separate big-endian certificate-record convention here.
    let raw_signature_type = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let signature_type = TicketSignatureType::from_raw(raw_signature_type)
        .ok_or(TicketParseError::UnsupportedSignatureType(raw_signature_type))?;
    let signature_body_offset = signature_type.envelope_size();

    if bytes.len() < signature_body_offset {
        return Err(TicketParseError::TruncatedSignatureEnvelope);
    }

    let body_end = signature_body_offset
        .checked_add(TICKET_BODY_SIZE)
        .ok_or(TicketParseError::TruncatedTicketBody)?;
    if bytes.len() < body_end {
        return Err(TicketParseError::TruncatedTicketBody);
    }

    // LibHac uses the absolute section_header_offset as the end of the
    // signed ticket file region. The known body is the minimum signed data;
    // validate the declared end before exposing any extended signed bytes.
    let body = &bytes[signature_body_offset..body_end];
    let declared_section_header_offset =
        usize::try_from(read_u32_le(body, SECTION_HEADER_OFFSET_OFFSET))
            .map_err(|_| TicketParseError::InvalidSectionHeaderOffset)?;
    let signed_body_end_offset = if declared_section_header_offset == 0 {
        // Preserve compatibility with legacy/minimal fixtures that omit the
        // section table and leave this field zero.
        body_end
    } else {
        if declared_section_header_offset < body_end
            || declared_section_header_offset > bytes.len()
        {
            return Err(TicketParseError::InvalidSectionHeaderOffset);
        }
        declared_section_header_offset
    };
    let format_version = body[FORMAT_VERSION_OFFSET];
    if format_version != TICKET_FORMAT_VERSION {
        return Err(TicketParseError::UnsupportedFormatVersion(format_version));
    }

    let raw_title_key_type = body[TITLE_KEY_TYPE_OFFSET];
    let title_key_type = TicketTitleKeyType::from_raw(raw_title_key_type)
        .ok_or(TicketParseError::UnsupportedTitleKeyType(raw_title_key_type))?;

    Ok(ParsedTicket {
        bytes,
        signature_type,
        title_key_type,
        signature_body_offset,
        signed_body_end_offset,
    })
}

pub fn abi_self_check() -> bool {
    TICKET_BODY_SIZE == 0x180
        && TICKET_SIGNED_DATA_SIZE == TICKET_BODY_SIZE
        && TICKET_ISSUER_SIZE == 0x40
        && TICKET_TITLE_KEY_BLOCK_SIZE == 0x100
        && TICKET_COMMON_TITLE_KEY_SIZE == 0x10
        && TICKET_FORMAT_VERSION == 2
        && TicketSignatureType::Rsa4096Sha1.envelope_size() == 0x240
        && TicketSignatureType::Rsa2048Sha1.envelope_size() == 0x140
        && TicketSignatureType::EcdsaSha1.envelope_size() == 0x80
        && TicketSignatureType::EcdsaSha256.envelope_size() == 0x80
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHTS_ID: [u8; 16] = [
        0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
        0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    ];

    fn make_ticket(signature_type: TicketSignatureType, title_key_type: u8) -> Vec<u8> {
        let body_offset = signature_type.envelope_size();
        let mut bytes = vec![0u8; body_offset + TICKET_BODY_SIZE];
        bytes[..4].copy_from_slice(&signature_type.raw_value().to_le_bytes());
        let signature_start = SIGNATURE_TYPE_SIZE;
        let signature_end = signature_start + signature_type.signature_size();
        bytes[signature_start..signature_end].fill(0x5a);
        let body = &mut bytes[body_offset..];
        body[ISSUER_OFFSET..ISSUER_OFFSET + 26]
            .copy_from_slice(b"Root-CA00000003-XS00000020");
        body[TITLE_KEY_BLOCK_OFFSET..TITLE_KEY_BLOCK_OFFSET + TICKET_COMMON_TITLE_KEY_SIZE]
            .copy_from_slice(&[0xa5; TICKET_COMMON_TITLE_KEY_SIZE]);
        body[FORMAT_VERSION_OFFSET] = TICKET_FORMAT_VERSION;
        body[TITLE_KEY_TYPE_OFFSET] = title_key_type;
        body[TICKET_VERSION_OFFSET..TICKET_VERSION_OFFSET + 2]
            .copy_from_slice(&2u16.to_le_bytes());
        body[LICENSE_TYPE_OFFSET] = 0;
        body[COMMON_KEY_ID_OFFSET] = 0x0f;
        body[TICKET_ID_OFFSET..TICKET_ID_OFFSET + 8]
            .copy_from_slice(&0x1122_3344_5566_7788u64.to_le_bytes());
        body[DEVICE_ID_OFFSET..DEVICE_ID_OFFSET + 8]
            .copy_from_slice(&0x8877_6655_4433_2211u64.to_le_bytes());
        body[RIGHTS_ID_OFFSET..RIGHTS_ID_OFFSET + RIGHTS_ID.len()]
            .copy_from_slice(&RIGHTS_ID);
        body[ACCOUNT_ID_OFFSET..ACCOUNT_ID_OFFSET + 4]
            .copy_from_slice(&0x1234_5678u32.to_le_bytes());
        body[SECTION_TOTAL_SIZE_OFFSET..SECTION_TOTAL_SIZE_OFFSET + 4]
            .copy_from_slice(&0x30u32.to_le_bytes());
        body[SECTION_HEADER_OFFSET_OFFSET..SECTION_HEADER_OFFSET_OFFSET + 4]
            .copy_from_slice(
                &u32::try_from(body_offset + TICKET_BODY_SIZE)
                    .expect("ticket fixture size fits u32")
                    .to_le_bytes(),
            );
        body[SECTION_COUNT_OFFSET..SECTION_COUNT_OFFSET + 2]
            .copy_from_slice(&2u16.to_le_bytes());
        body[SECTION_ENTRY_SIZE_OFFSET..SECTION_ENTRY_SIZE_OFFSET + 2]
            .copy_from_slice(&0x10u16.to_le_bytes());
        bytes
    }

    #[test]
    fn signed_body_excludes_envelope_and_appended_sections_remain_untrusted() {
        let mut bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();
        let section_data = [0xa7, 0x01, 0x02, 0x03, 0x04, 0x05];
        bytes.extend_from_slice(&section_data);

        let parsed = parse_ticket(&bytes).unwrap();
        assert_eq!(parsed.signed_ticket_body().len(), TICKET_BODY_SIZE);
        assert_eq!(
            parsed.signed_ticket_body(),
            &bytes[body_offset..body_offset + TICKET_BODY_SIZE]
        );
        assert_eq!(parsed.trailing_data(), &section_data);

        // Changing appended bytes never changes the signed message. Consumers
        // must not use this opaque suffix as authenticated ticket policy data.
        let mut changed_sections = bytes.clone();
        *changed_sections.last_mut().unwrap() ^= 0xff;
        let changed = parse_ticket(&changed_sections).unwrap();
        assert_eq!(changed.signed_ticket_body(), parsed.signed_ticket_body());
        assert_ne!(changed.trailing_data(), parsed.trailing_data());
    }

    #[test]
    fn signed_extent_uses_declared_absolute_section_header_offset() {
        let mut bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();
        let minimum_end = body_offset + TICKET_BODY_SIZE;
        let extended_end = minimum_end + 0x20;
        let section_data = [0xde, 0xad, 0xbe, 0xef];

        bytes.extend_from_slice(&[0x5a; 0x20]);
        bytes.extend_from_slice(&section_data);
        let field = body_offset + SECTION_HEADER_OFFSET_OFFSET;
        bytes[field..field + 4].copy_from_slice(&(extended_end as u32).to_le_bytes());

        let parsed = parse_ticket(&bytes).unwrap();
        assert_eq!(parsed.section_header_offset(), extended_end as u32);
        assert_eq!(parsed.signed_ticket_body().len(), TICKET_BODY_SIZE + 0x20);
        assert_eq!(&parsed.signed_ticket_body()[TICKET_BODY_SIZE..], &[0x5a; 0x20]);
        assert_eq!(parsed.trailing_data(), &section_data);
    }

    #[test]
    fn rejects_section_header_offsets_inside_body_or_past_input() {
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();
        let field = body_offset + SECTION_HEADER_OFFSET_OFFSET;

        let mut inside_body = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        inside_body[field..field + 4]
            .copy_from_slice(&((body_offset + TICKET_BODY_SIZE - 1) as u32).to_le_bytes());
        assert_eq!(
            parse_ticket(&inside_body).err(),
            Some(TicketParseError::InvalidSectionHeaderOffset),
        );

        let mut past_input = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        let declared_end = (past_input.len() + 1) as u32;
        past_input[field..field + 4].copy_from_slice(&declared_end.to_le_bytes());
        assert_eq!(
            parse_ticket(&past_input).err(),
            Some(TicketParseError::InvalidSectionHeaderOffset),
        );
    }

    #[test]
    fn uses_little_endian_signature_id_and_exact_ticket_body_layout() {
        let bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        assert_eq!(&bytes[..4], &[0x04, 0x00, 0x01, 0x00]);
        assert_eq!(TICKET_BODY_SIZE, 0x180);
        assert_eq!(TICKET_SIGNED_DATA_SIZE, 0x180);

        let parsed = parse_ticket(&bytes).unwrap();
        let body_offset = parsed.signature_body_offset();
        assert_eq!(parsed.format_version(), 2);
        assert_eq!(parsed.ticket_version(), 2);
        assert_eq!(bytes[body_offset + FORMAT_VERSION_OFFSET], 2);
        assert_eq!(
            &bytes[body_offset + TICKET_VERSION_OFFSET..body_offset + TICKET_VERSION_OFFSET + 2],
            &[0x02, 0x00],
        );

        let mut big_endian_type = bytes.clone();
        big_endian_type[..4].copy_from_slice(
            &TicketSignatureType::Rsa2048Sha256.raw_value().to_be_bytes(),
        );
        assert!(matches!(
            parse_ticket(&big_endian_type),
            Err(TicketParseError::UnsupportedSignatureType(_))
        ));
    }

    #[test]
    fn parses_all_documented_signature_envelope_sizes() {
        let types = [
            TicketSignatureType::Rsa4096Sha1,
            TicketSignatureType::Rsa2048Sha1,
            TicketSignatureType::EcdsaSha1,
            TicketSignatureType::Rsa4096Sha256,
            TicketSignatureType::Rsa2048Sha256,
            TicketSignatureType::EcdsaSha256,
        ];
        for signature_type in types {
            let bytes = make_ticket(signature_type, 0);
            let parsed = parse_ticket(&bytes).unwrap();
            assert_eq!(parsed.signature_type(), signature_type);
            assert_eq!(parsed.signature_body_offset(), signature_type.envelope_size());
            assert_eq!(parsed.signature().len(), signature_type.signature_size());
            assert_eq!(parsed.signature_padding().len(), signature_type.padding_size());
            assert_eq!(parsed.signed_ticket_body().len(), TICKET_BODY_SIZE);
        }
    }

    #[test]
    fn exposes_common_ticket_metadata_and_encrypted_key_without_authenticating_it() {
        let bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        let parsed = parse_ticket(&bytes).unwrap();
        assert_eq!(parsed.format_version(), TICKET_FORMAT_VERSION);
        assert_eq!(parsed.ticket_version(), 2);
        assert_eq!(parsed.title_key_type(), TicketTitleKeyType::Aes128Cbc);
        assert_eq!(parsed.license_type(), 0);
        assert_eq!(parsed.common_key_id(), 0x0f);
        assert_eq!(parsed.ticket_id(), 0x1122_3344_5566_7788);
        assert_eq!(parsed.device_id(), 0x8877_6655_4433_2211);
        assert_eq!(parsed.rights_id(), &RIGHTS_ID);
        assert_eq!(parsed.account_id(), 0x1234_5678);
        assert_eq!(parsed.section_total_size(), 0x30);
        assert_eq!(
            parsed.section_header_offset(),
            (TicketSignatureType::Rsa2048Sha256.envelope_size() + TICKET_BODY_SIZE) as u32,
        );
        assert_eq!(parsed.section_count(), 2);
        assert_eq!(parsed.section_entry_size(), 0x10);
        assert_eq!(parsed.encrypted_common_title_key(), Some(&[0xa5; 16]));
        assert!(parsed.personalized_title_key_ciphertext().is_none());
    }

    #[test]
    fn distinguishes_personalized_title_key_blocks_without_unwrapping_them() {
        let bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 1);
        let parsed = parse_ticket(&bytes).unwrap();
        assert_eq!(parsed.title_key_type(), TicketTitleKeyType::Rsa2048);
        assert!(parsed.encrypted_common_title_key().is_none());
        assert_eq!(
            parsed.personalized_title_key_ciphertext().unwrap(),
            parsed.encrypted_title_key_block()
        );
    }

    #[test]
    fn rejects_unknown_signature_types_and_malformed_file_sizes() {
        let mut bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        bytes[..4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        assert_eq!(
            parse_ticket(&bytes).err(),
            Some(TicketParseError::UnsupportedSignatureType(0xdead_beef))
        );

        let bytes = [0u8; 3];
        assert_eq!(parse_ticket(&bytes).err(), Some(TicketParseError::InputTooSmall));

        let bytes = make_ticket(TicketSignatureType::Rsa4096Sha1, 0);
        assert_eq!(
            parse_ticket(&bytes[..bytes.len() - 1]).err(),
            Some(TicketParseError::TruncatedTicketBody)
        );

        let mut extended = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        extended.extend_from_slice(&[0xaa, 0xbb, 0xcc]);
        let parsed = parse_ticket(&extended).unwrap();
        assert_eq!(parsed.trailing_data(), &[0xaa, 0xbb, 0xcc]);

        let oversized = vec![0u8; MAXIMUM_TICKET_FILE_SIZE + 1];
        assert_eq!(
            parse_ticket(&oversized).err(),
            Some(TicketParseError::InputTooLarge)
        );
    }

    #[test]
    fn rejects_unsupported_format_versions_and_title_key_types() {
        let mut bytes = make_ticket(TicketSignatureType::Rsa2048Sha256, 0);
        let body_offset = TicketSignatureType::Rsa2048Sha256.envelope_size();

        bytes[body_offset + FORMAT_VERSION_OFFSET] = 1;
        assert_eq!(
            parse_ticket(&bytes).err(),
            Some(TicketParseError::UnsupportedFormatVersion(1))
        );

        bytes[body_offset + FORMAT_VERSION_OFFSET] = TICKET_FORMAT_VERSION;
        bytes[body_offset + TITLE_KEY_TYPE_OFFSET] = 2;
        assert_eq!(
            parse_ticket(&bytes).err(),
            Some(TicketParseError::UnsupportedTitleKeyType(2))
        );
    }

    #[test]
    fn reports_ticket_module_abi_contract() {
        assert!(abi_self_check());
    }
}
