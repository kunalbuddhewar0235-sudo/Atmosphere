//! Bounded NACP control metadata and Control RomFS icon extraction.
//!
//! NACP is treated as display metadata only. Title identity, update/DLC
//! relationships and launch eligibility must continue to come from verified
//! CNMT/NCA records, never from these strings or filenames.

use crate::romfs::{RomFsError, RomFsReader};

pub const NACP_SIZE: usize = 0x4000;
pub const NACP_LANGUAGE_COUNT: usize = 16;
pub const NACP_LANGUAGE_ENTRY_SIZE: usize = 0x300;
pub const NACP_TITLE_BYTES: usize = 0x200;
pub const NACP_PUBLISHER_BYTES: usize = 0x100;
pub const NACP_DISPLAY_VERSION_OFFSET: usize = 0x3060;
pub const NACP_DISPLAY_VERSION_BYTES: usize = 0x10;
pub const MAX_CONTROL_ICON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum NacpLanguage {
    AmericanEnglish = 0,
    BritishEnglish = 1,
    Japanese = 2,
    French = 3,
    German = 4,
    LatinAmericanSpanish = 5,
    Spanish = 6,
    Italian = 7,
    Dutch = 8,
    CanadianFrench = 9,
    Portuguese = 10,
    Russian = 11,
    Korean = 12,
    TraditionalChinese = 13,
    SimplifiedChinese = 14,
    BrazilianPortuguese = 15,
}

impl NacpLanguage {
    pub const fn icon_filename(self) -> &'static str {
        match self {
            Self::AmericanEnglish => "icon_AmericanEnglish.dat",
            Self::BritishEnglish => "icon_BritishEnglish.dat",
            Self::Japanese => "icon_Japanese.dat",
            Self::French => "icon_French.dat",
            Self::German => "icon_German.dat",
            Self::LatinAmericanSpanish => "icon_LatinAmericanSpanish.dat",
            Self::Spanish => "icon_Spanish.dat",
            Self::Italian => "icon_Italian.dat",
            Self::Dutch => "icon_Dutch.dat",
            Self::CanadianFrench => "icon_CanadianFrench.dat",
            Self::Portuguese => "icon_Portuguese.dat",
            Self::Russian => "icon_Russian.dat",
            Self::Korean => "icon_Korean.dat",
            Self::TraditionalChinese => "icon_TraditionalChinese.dat",
            Self::SimplifiedChinese => "icon_SimplifiedChinese.dat",
            Self::BrazilianPortuguese => "icon_BrazilianPortuguese.dat",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NacpLanguageMetadata {
    pub language: NacpLanguage,
    pub title: String,
    pub publisher: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NacpMetadata {
    pub languages: Vec<NacpLanguageMetadata>,
    pub display_version: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NacpError {
    InvalidSize,
    InvalidUtf8,
    NoUsableLanguage,
    RomFs(RomFsError),
    IconTooLarge,
    InvalidIconFormat,
    MissingIcon,
}

fn read_c_string(bytes: &[u8]) -> Result<String, NacpError> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let value = std::str::from_utf8(&bytes[..end]).map_err(|_| NacpError::InvalidUtf8)?;
    Ok(value.trim().to_owned())
}

/// Parse the fixed-size NACP structure. Language entries are returned in
/// canonical NACP order; callers choose the display language explicitly.
pub fn parse_nacp(bytes: &[u8]) -> Result<NacpMetadata, NacpError> {
    if bytes.len() != NACP_SIZE { return Err(NacpError::InvalidSize); }
    const LANGUAGES: [NacpLanguage; NACP_LANGUAGE_COUNT] = [
        NacpLanguage::AmericanEnglish, NacpLanguage::BritishEnglish,
        NacpLanguage::Japanese, NacpLanguage::French, NacpLanguage::German,
        NacpLanguage::LatinAmericanSpanish, NacpLanguage::Spanish,
        NacpLanguage::Italian, NacpLanguage::Dutch, NacpLanguage::CanadianFrench,
        NacpLanguage::Portuguese, NacpLanguage::Russian, NacpLanguage::Korean,
        NacpLanguage::TraditionalChinese, NacpLanguage::SimplifiedChinese,
        NacpLanguage::BrazilianPortuguese,
    ];
    let mut languages = Vec::new();
    languages.try_reserve_exact(NACP_LANGUAGE_COUNT).map_err(|_| NacpError::InvalidSize)?;
    for (index, language) in LANGUAGES.into_iter().enumerate() {
        let start = index * NACP_LANGUAGE_ENTRY_SIZE;
        let title = read_c_string(&bytes[start..start + NACP_TITLE_BYTES])?;
        let publisher = read_c_string(&bytes[start + NACP_TITLE_BYTES..start + NACP_LANGUAGE_ENTRY_SIZE])?;
        if !title.is_empty() {
            languages.push(NacpLanguageMetadata { language, title, publisher });
        }
    }
    if languages.is_empty() { return Err(NacpError::NoUsableLanguage); }
    let display_version = read_c_string(
        &bytes[NACP_DISPLAY_VERSION_OFFSET..NACP_DISPLAY_VERSION_OFFSET + NACP_DISPLAY_VERSION_BYTES],
    )?;
    Ok(NacpMetadata { languages, display_version })
}

/// Select the first available language from a caller-provided preference list.
pub fn select_language<'a>(
    metadata: &'a NacpMetadata,
    preferences: &[NacpLanguage],
) -> Option<&'a NacpLanguageMetadata> {
    preferences.iter().find_map(|language| metadata.languages.iter().find(|entry| entry.language == *language))
}

/// Read a bounded file from a verified RomFS without retaining an unbounded
/// package-sized allocation. The caller controls the maximum accepted size.
pub fn read_romfs_file_bounded(
    reader: &RomFsReader,
    path: &str,
    maximum_bytes: usize,
) -> Result<Vec<u8>, NacpError> {
    let handle = reader.open_file(path).map_err(NacpError::RomFs)?;
    let size = usize::try_from(handle.byte_len).map_err(|_| NacpError::InvalidSize)?;
    if size > maximum_bytes { return Err(NacpError::IconTooLarge); }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(|_| NacpError::InvalidSize)?;
    bytes.resize(size, 0);
    let mut offset = 0usize;
    while offset < size {
        let count = (size - offset).min(crate::romfs::MAX_ROMFS_READ_BYTES);
        let read = reader.read_file_at(handle, offset as u64, &mut bytes[offset..offset + count])
            .map_err(NacpError::RomFs)?;
        if read == 0 { return Err(NacpError::RomFs(RomFsError::OutOfBounds)); }
        offset += read;
    }
    Ok(bytes)
}

/// Extract NACP and the first available language icon from a Control RomFS.
/// Icon bytes are returned unchanged after basic format validation; no unsafe
/// decoder or unbounded decompression is performed here.
pub fn extract_control_metadata(
    reader: &RomFsReader,
    language_preferences: &[NacpLanguage],
) -> Result<(NacpMetadata, NacpLanguage, Vec<u8>), NacpError> {
    let nacp_bytes = read_romfs_file_bounded(reader, "control.nacp", NACP_SIZE)?;
    let metadata = parse_nacp(&nacp_bytes)?;
    let selected = select_language(&metadata, language_preferences)
        .or_else(|| metadata.languages.iter().find(|v| v.language == NacpLanguage::AmericanEnglish))
        .or_else(|| metadata.languages.first())
        .ok_or(NacpError::NoUsableLanguage)?;
    let mut candidates = Vec::with_capacity(2);
    candidates.push(selected.language);
    if selected.language != NacpLanguage::AmericanEnglish {
        candidates.push(NacpLanguage::AmericanEnglish);
    }
    for language in candidates {
        match read_romfs_file_bounded(reader, language.icon_filename(), MAX_CONTROL_ICON_BYTES) {
            Ok(icon) if is_supported_icon(&icon) => return Ok((metadata, language, icon)),
            Ok(_) => return Err(NacpError::InvalidIconFormat),
            Err(NacpError::RomFs(RomFsError::PathNotFound)) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(NacpError::MissingIcon)
}

fn is_supported_icon(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
}

pub const fn abi_self_check() -> bool {
    NACP_SIZE == 0x4000
        && NACP_LANGUAGE_COUNT * NACP_LANGUAGE_ENTRY_SIZE == 0x3000
        && NACP_DISPLAY_VERSION_OFFSET + NACP_DISPLAY_VERSION_BYTES <= NACP_SIZE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        let mut bytes = vec![0u8; NACP_SIZE];
        bytes[..11].copy_from_slice(b"Test Game\0\0");
        bytes[0x200..0x20a].copy_from_slice(b"Publisher\0");
        bytes[NACP_LANGUAGE_ENTRY_SIZE..NACP_LANGUAGE_ENTRY_SIZE + 12]
            .copy_from_slice(b"Second Title");
        bytes[NACP_DISPLAY_VERSION_OFFSET..NACP_DISPLAY_VERSION_OFFSET + 6]
            .copy_from_slice(b"1.2.3\0");
        bytes
    }

    #[test]
    fn parses_language_metadata_and_display_version() {
        let parsed = parse_nacp(&fixture()).unwrap();
        assert_eq!(parsed.languages.len(), 2);
        assert_eq!(parsed.languages[0].title, "Test Game");
        assert_eq!(parsed.languages[0].publisher, "Publisher");
        assert_eq!(parsed.display_version, "1.2.3");
    }

    #[test]
    fn language_selection_obeys_explicit_preference_order() {
        let parsed = parse_nacp(&fixture()).unwrap();
        let selected = select_language(&parsed, &[NacpLanguage::Japanese, NacpLanguage::BritishEnglish]).unwrap();
        assert_eq!(selected.language, NacpLanguage::BritishEnglish);
    }

    #[test]
    fn rejects_wrong_size_and_empty_title_catalog() {
        assert_eq!(parse_nacp(&[0; 10]), Err(NacpError::InvalidSize));
        assert_eq!(parse_nacp(&vec![0; NACP_SIZE]), Err(NacpError::NoUsableLanguage));
    }

    #[test]
    fn recognizes_only_png_and_jpeg_signatures() {
        assert!(is_supported_icon(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_supported_icon(&[0xff, 0xd8, 0xff, 0]));
        assert!(!is_supported_icon(b"not an image"));
    }
}
