//! Bounded NACP control metadata and Control RomFS icon extraction.
//!
//! NACP is treated as display metadata only. Title identity, update/DLC
//! relationships and launch eligibility must continue to come from verified
//! CNMT/NCA records, never from these strings or filenames.

use crate::romfs::{RomFsError, RomFsReader};
use crate::memory_pools::{reserve_active_memory_pool, MemoryPoolKind, MemoryPoolError, MemoryPoolLease};
use core::ops::Deref;
use crate::{
    cnmt_catalog::{reconcile_verified_cnmt_with_pfs0, CatalogValidationError, VerifiedPackageCatalog},
    cnmt_title_loader::VerifiedCnmt,
    metadata_nca_loader::{
        discover_verified_cnmt_from_pfs0_package,
        discover_verified_cnmt_from_xci_inspection,
        MetadataNcaDiscoveryError,
    },
    nca_romfs::NcaRomFsError,
    package::{
        pfs0::{Pfs0Archive, Pfs0Error},
        xci::{XciError, XciReader},
        ReadAt,
    },
};
use std::sync::Arc;
use crate::sha256::Sha256;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
    pub const fn from_index(index: u32) -> Option<Self> {
        match index {
            0 => Some(Self::AmericanEnglish),
            1 => Some(Self::BritishEnglish),
            2 => Some(Self::Japanese),
            3 => Some(Self::French),
            4 => Some(Self::German),
            5 => Some(Self::LatinAmericanSpanish),
            6 => Some(Self::Spanish),
            7 => Some(Self::Italian),
            8 => Some(Self::Dutch),
            9 => Some(Self::CanadianFrench),
            10 => Some(Self::Portuguese),
            11 => Some(Self::Russian),
            12 => Some(Self::Korean),
            13 => Some(Self::TraditionalChinese),
            14 => Some(Self::SimplifiedChinese),
            15 => Some(Self::BrazilianPortuguese),
            _ => None,
        }
    }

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
    /// Retains the System-pool charge while parsed language strings are alive.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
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
    CacheIo,
    NcaRomFs(NcaRomFsError),
    MissingControlRomFs,
    MissingControlContent,
    AmbiguousControlContent,
    Package(Pfs0Error),
    Xci(XciError),
    MetadataNca(MetadataNcaDiscoveryError),
    Catalog(CatalogValidationError),
    MemoryPool(MemoryPoolError),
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
    let maximum_parse_bytes = NACP_LANGUAGE_COUNT
        .checked_mul(NACP_LANGUAGE_ENTRY_SIZE + core::mem::size_of::<NacpLanguageMetadata>())
        .and_then(|bytes| bytes.checked_add(NACP_DISPLAY_VERSION_BYTES + core::mem::size_of::<NacpMetadata>() + 64))
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(NacpError::InvalidSize)?;
    let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, maximum_parse_bytes)
        .map_err(NacpError::MemoryPool)?;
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
    let retained_bytes = languages.capacity()
        .checked_mul(core::mem::size_of::<NacpLanguageMetadata>())
        .and_then(|bytes| languages.iter().try_fold(bytes, |total, entry| {
            total.checked_add(entry.title.capacity())
                .and_then(|value| value.checked_add(entry.publisher.capacity()))
        }))
        .and_then(|bytes| bytes.checked_add(display_version.capacity() + core::mem::size_of::<NacpMetadata>() + 64))
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(NacpError::InvalidSize)?;
    if let Some(lease) = pool_lease.as_mut() {
        lease.resize(retained_bytes).map_err(NacpError::MemoryPool)?;
    }
    Ok(NacpMetadata { languages, display_version, _pool_lease: pool_lease.map(Arc::new) })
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
struct PoolTrackedRomFsBytes {
    bytes: Vec<u8>,
    pool_lease: Option<MemoryPoolLease>,
}

impl Deref for PoolTrackedRomFsBytes {
    type Target = [u8];
    fn deref(&self) -> &Self::Target { &self.bytes }
}

fn read_romfs_file_bounded_in_pool(
    reader: &RomFsReader,
    path: &str,
    maximum_bytes: usize,
    pool: MemoryPoolKind,
) -> Result<PoolTrackedRomFsBytes, NacpError> {
    let handle = reader.open_file(path).map_err(NacpError::RomFs)?;
    let size = usize::try_from(handle.byte_len).map_err(|_| NacpError::InvalidSize)?;
    if size > maximum_bytes { return Err(NacpError::IconTooLarge); }
    let pool_lease = reserve_active_memory_pool(pool, size.max(1) as u64)
        .map_err(NacpError::MemoryPool)?;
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
    Ok(PoolTrackedRomFsBytes { bytes, pool_lease })
}

pub fn read_romfs_file_bounded(
    reader: &RomFsReader,
    path: &str,
    maximum_bytes: usize,
) -> Result<Vec<u8>, NacpError> {
    read_romfs_file_bounded_in_pool(reader, path, maximum_bytes, MemoryPoolKind::System)
        .map(|tracked| tracked.bytes)
}

/// Extract NACP and the first available language icon from a Control RomFS.
/// Icon bytes are returned unchanged after basic format validation; no unsafe
/// decoder or unbounded decompression is performed here.
fn extract_control_metadata_tracked(
    reader: &RomFsReader,
    language_preferences: &[NacpLanguage],
) -> Result<(NacpMetadata, NacpLanguage, PoolTrackedRomFsBytes), NacpError> {
    let nacp_bytes = read_romfs_file_bounded_in_pool(
        reader,
        "control.nacp",
        NACP_SIZE,
        MemoryPoolKind::System,
    )?;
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
        match read_romfs_file_bounded_in_pool(
            reader,
            language.icon_filename(),
            MAX_CONTROL_ICON_BYTES,
            MemoryPoolKind::Applet,
        ) {
            Ok(icon) if is_supported_icon(&icon) => return Ok((metadata, language, icon)),
            Ok(_) => return Err(NacpError::InvalidIconFormat),
            Err(NacpError::RomFs(RomFsError::PathNotFound)) => continue,
            Err(error) => return Err(error),
        }
    }
    Err(NacpError::MissingIcon)
}

pub fn extract_control_metadata(
    reader: &RomFsReader,
    language_preferences: &[NacpLanguage],
) -> Result<(NacpMetadata, NacpLanguage, Vec<u8>), NacpError> {
    let (metadata, language, icon) =
        extract_control_metadata_tracked(reader, language_preferences)?;
    Ok((metadata, language, icon.bytes))
}


/// Complete display-metadata result extracted from a Control NCA whose
/// CNMT identity, NCA header Sign1 and RomFS IVFC tree were authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractedControlLibraryMetadata {
    pub title_id: u64,
    pub title_version: u32,
    pub title: String,
    pub publisher: String,
    pub display_version: String,
    pub language: NacpLanguage,
    /// Shared so cloning library rows does not duplicate the large icon buffer.
    pub icon_bytes: Arc<Vec<u8>>,
    /// Keeps the Applet-pool icon charge alive with the shared bytes.
    pub _icon_pool_lease: Option<Arc<MemoryPoolLease>>,
    /// Bounds the small cloned display strings retained alongside the icon.
    pub _metadata_pool_lease: Option<Arc<MemoryPoolLease>>,
}

/// CNMT ContentType::Control and NCA ContentType::Control use different enums.
pub const CNMT_CONTENT_TYPE_CONTROL: u8 = 3;
pub const NCA_CONTENT_TYPE_CONTROL: u8 = 2;

/// Connect the authenticated package -> Control NCA -> IVFC RomFS -> NACP
/// and icon pipeline. The content ID is matched against the verified CNMT and
/// package catalog; it is never inferred from a filename. The optional cache
/// uses the authenticated base title ID and CNMT version as its identity.
pub fn extract_control_library_metadata_from_verified_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    control_content_id: &[u8; 16],
    language_preferences: &[NacpLanguage],
    icon_cache_root: Option<&Path>,
) -> Result<ExtractedControlLibraryMetadata, NacpError> {
    let romfs_source = crate::nca_romfs::open_cnmt_content_romfs_from_owned_package(
        source,
        archive,
        cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        control_content_id,
        CNMT_CONTENT_TYPE_CONTROL,
        NCA_CONTENT_TYPE_CONTROL,
    )
    .map_err(NacpError::NcaRomFs)?
    .ok_or(NacpError::MissingControlRomFs)?;
    let reader = RomFsReader::open(romfs_source).map_err(NacpError::RomFs)?;
    let (metadata, language, icon_bytes) =
        extract_control_metadata_tracked(&reader, language_preferences)?;
    let localized = metadata.languages.iter()
        .find(|entry| entry.language == language)
        .ok_or(NacpError::NoUsableLanguage)?;

    let title_id = cnmt.summary().title_id;
    let title_version = cnmt.summary().version;
    if let Some(root) = icon_cache_root {
        store_cached_icon(root, title_id, title_version, language, icon_bytes.bytes.as_slice())?;
    }
    let metadata_string_bytes = localized.title.capacity()
        .checked_add(localized.publisher.capacity())
        .and_then(|bytes| bytes.checked_add(metadata.display_version.capacity()))
        .and_then(|bytes| bytes.checked_add(core::mem::size_of::<ExtractedControlLibraryMetadata>() + 64))
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(NacpError::InvalidSize)?;
    let metadata_pool_lease = reserve_active_memory_pool(
        MemoryPoolKind::System,
        metadata_string_bytes.max(1),
    ).map_err(NacpError::MemoryPool)?;

    Ok(ExtractedControlLibraryMetadata {
        title_id,
        title_version,
        title: localized.title.clone(),
        publisher: localized.publisher.clone(),
        display_version: metadata.display_version,
        language,
        icon_bytes: Arc::new(icon_bytes.bytes),
        _icon_pool_lease: icon_bytes.pool_lease.map(Arc::new),
        _metadata_pool_lease: metadata_pool_lease.map(Arc::new),
    })
}

/// Select the unique Control NCA named by a verified CNMT and extract
/// its NACP/icon metadata. Call this for the authenticated base-game package
/// when creating a library record; filenames and package display names are
/// never used to select the Control content.
pub fn extract_base_control_library_metadata_from_verified_package(
    source: Arc<dyn ReadAt + Send + Sync>,
    archive: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    language_preferences: &[NacpLanguage],
    icon_cache_root: Option<&Path>,
) -> Result<ExtractedControlLibraryMetadata, NacpError> {
    let mut control_records = cnmt.content_records()
        .iter()
        .filter(|record| record.content_type == CNMT_CONTENT_TYPE_CONTROL);
    let control = control_records.next().ok_or(NacpError::MissingControlContent)?;
    if control_records.next().is_some() {
        return Err(NacpError::AmbiguousControlContent);
    }
    extract_control_library_metadata_from_verified_package(
        source,
        archive,
        cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        &control.content_id,
        language_preferences,
        icon_cache_root,
    )
}

/// End-to-end NSP/PFS0 library metadata path. A single immutable source is
/// parsed once for package content lookup, then its Meta NCA is independently
/// authenticated and its CNMT reconciled against the exact outer package
/// entries. Only the unique CNMT Control record is mounted for NACP/icon
/// extraction. The filesystem index is explicit because NCA sections are not
/// assumed to use the same index on every title.
pub fn extract_base_control_library_metadata_from_owned_pfs0(
    source: Arc<dyn ReadAt + Send + Sync>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    metadata_filesystem_index: usize,
    language_preferences: &[NacpLanguage],
    icon_cache_root: Option<&Path>,
) -> Result<ExtractedControlLibraryMetadata, NacpError> {
    if !source.is_stable() {
        return Err(NacpError::Package(Pfs0Error::SourceChanged));
    }
    let archive = Pfs0Archive::parse(source.as_ref()).map_err(NacpError::Package)?;
    let cnmt = discover_verified_cnmt_from_pfs0_package(
        source.as_ref(),
        prod_keys_contents,
        title_keys_contents,
        metadata_filesystem_index,
    )
    .map_err(NacpError::MetadataNca)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&archive, &cnmt)
        .map_err(NacpError::Catalog)?;

    extract_base_control_library_metadata_from_verified_package(
        source.clone(),
        &archive,
        &cnmt,
        &catalog,
        prod_keys_contents,
        title_keys_contents,
        language_preferences,
        icon_cache_root,
    )
}

/// End-to-end XCI secure-partition Control metadata path. The verified
/// secure HFS0 entries are projected into the common PFS0 catalog view without
/// copying NCA contents. Meta NCA/CNMT authentication and Control NCA
/// reconciliation are the same strict operations used for NSP.
pub fn extract_base_control_library_metadata_from_owned_xci(
    source: Arc<dyn ReadAt + Send + Sync>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    metadata_filesystem_index: usize,
    language_preferences: &[NacpLanguage],
    icon_cache_root: Option<&Path>,
) -> Result<ExtractedControlLibraryMetadata, NacpError> {
    if !source.is_stable() {
        return Err(NacpError::Xci(XciError::SourceChanged));
    }
    // Keep a separate Arc alive for the borrowed XCI inspection/archive;
    // the original Arc can then be moved into the authenticated Control loader.
    let xci_source = source.clone();
    let inspection = XciReader::parse(xci_source.as_ref()).map_err(NacpError::Xci)?;
    let archive = inspection.secure_package_archive().map_err(NacpError::Package)?;
    let cnmt = discover_verified_cnmt_from_xci_inspection(
        &inspection,
        prod_keys_contents,
        title_keys_contents,
        metadata_filesystem_index,
    ).map_err(NacpError::MetadataNca)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&archive, &cnmt)
        .map_err(NacpError::Catalog)?;

    extract_base_control_library_metadata_from_verified_package(
        source,
        &archive,
        &cnmt,
        &catalog,
        prod_keys_contents,
        title_keys_contents,
        language_preferences,
        icon_cache_root,
    )
}

fn is_supported_icon(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
}


const ICON_CACHE_MAGIC: &[u8; 8] = b"PNICON01";
const ICON_CACHE_VERSION: u32 = 1;
const ICON_CACHE_HEADER_BYTES: usize = 8 + 4 + 8 + 4 + 1 + 4 + 32;
static ICON_CACHE_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn icon_cache_path(root: &Path, title_id: u64, title_version: u32, language: NacpLanguage) -> PathBuf {
    root.join(format!("{title_id:016x}-v{title_version}-{}.picon", language as usize))
}

fn icon_digest(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.finalize()
}

/// Load a cached icon only when its title/language identity, schema, length,
/// image signature and SHA-256 digest all validate.
pub fn load_cached_icon(
    root: &Path,
    title_id: u64,
    title_version: u32,
    language: NacpLanguage,
) -> Result<Option<Vec<u8>>, NacpError> {
    let path = icon_cache_path(root, title_id, title_version, language);
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(NacpError::CacheIo),
    };
    let metadata = file.metadata().map_err(|_| NacpError::CacheIo)?;
    if metadata.len() < ICON_CACHE_HEADER_BYTES as u64
        || metadata.len() > (ICON_CACHE_HEADER_BYTES + MAX_CONTROL_ICON_BYTES) as u64 {
        return Ok(None);
    }
    let mut header = [0u8; ICON_CACHE_HEADER_BYTES];
    file.read_exact(&mut header).map_err(|_| NacpError::CacheIo)?;
    if &header[..8] != ICON_CACHE_MAGIC
        || u32::from_le_bytes(header[8..12].try_into().unwrap()) != ICON_CACHE_VERSION
        || u64::from_le_bytes(header[12..20].try_into().unwrap()) != title_id
        || u32::from_le_bytes(header[20..24].try_into().unwrap()) != title_version
        || header[24] != language as u8 {
        return Ok(None);
    }
    let payload_len = u32::from_le_bytes(header[25..29].try_into().unwrap()) as usize;
    if payload_len == 0 || payload_len > MAX_CONTROL_ICON_BYTES
        || metadata.len() != (ICON_CACHE_HEADER_BYTES + payload_len) as u64 {
        return Ok(None);
    }
    let mut payload = Vec::new();
    payload.try_reserve_exact(payload_len).map_err(|_| NacpError::InvalidSize)?;
    payload.resize(payload_len, 0);
    file.read_exact(&mut payload).map_err(|_| NacpError::CacheIo)?;
    if !is_supported_icon(&payload) { return Ok(None); }
    if icon_digest(&payload).as_slice() != &header[29..61] { return Ok(None); }
    Ok(Some(payload))
}

/// Persist an extracted icon using a versioned, identity-bound, checksummed
/// record and same-directory atomic rename. Temporary files are unique.
pub fn store_cached_icon(
    root: &Path,
    title_id: u64,
    title_version: u32,
    language: NacpLanguage,
    icon: &[u8],
) -> Result<(), NacpError> {
    if title_id == 0 || icon.is_empty() || icon.len() > MAX_CONTROL_ICON_BYTES
        || !is_supported_icon(icon) {
        return Err(NacpError::InvalidIconFormat);
    }
    std::fs::create_dir_all(root).map_err(|_| NacpError::CacheIo)?;
    let mut header = [0u8; ICON_CACHE_HEADER_BYTES];
    header[..8].copy_from_slice(ICON_CACHE_MAGIC);
    header[8..12].copy_from_slice(&ICON_CACHE_VERSION.to_le_bytes());
    header[12..20].copy_from_slice(&title_id.to_le_bytes());
    header[20..24].copy_from_slice(&title_version.to_le_bytes());
    header[24] = language as u8;
    let payload_len = u32::try_from(icon.len()).map_err(|_| NacpError::IconTooLarge)?;
    header[25..29].copy_from_slice(&payload_len.to_le_bytes());
    header[29..61].copy_from_slice(&icon_digest(icon));
    let final_path = icon_cache_path(root, title_id, title_version, language);
    let sequence = ICON_CACHE_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temp_path = root.join(format!(".icon-{}-{sequence}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(&temp_path).map_err(|_| NacpError::CacheIo)?;
        file.write_all(&header).and_then(|_| file.write_all(icon))
            .and_then(|_| file.sync_all()).map_err(|_| NacpError::CacheIo)?;
        std::fs::rename(&temp_path, &final_path).map_err(|_| NacpError::CacheIo)?;
        if let Ok(directory) = std::fs::File::open(root) { let _ = directory.sync_all(); }
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp_path); }
    result
}

/// C ABI result for authenticated base-game Control metadata extraction.
/// Text fields are UTF-8 byte strings written to caller-owned buffers without
/// a trailing NUL. The icon buffer receives validated PNG/JPEG bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeanutsControlMetadataReportFfi {
    pub abi_version: u32,
    pub status: i32,
    pub title_id: u64,
    pub title_version: u32,
    pub language: u32,
    pub title_len: u32,
    pub publisher_len: u32,
    pub display_version_len: u32,
    pub icon_len: u32,
}

pub const CONTROL_METADATA_ABI_VERSION: u32 = 1;
pub const CONTROL_METADATA_OK: i32 = 0;
pub const CONTROL_METADATA_INVALID_FD: i32 = -1;
pub const CONTROL_METADATA_INVALID_ARGUMENT: i32 = -2;
pub const CONTROL_METADATA_SOURCE_OPEN_FAILED: i32 = -3;
pub const CONTROL_METADATA_EXTRACTION_FAILED: i32 = -4;
pub const CONTROL_METADATA_BUFFER_TOO_SMALL: i32 = -5;

/// Extract Control NACP/icon metadata from an owned NSP/PFS0 descriptor.
///
/// # Safety
/// The descriptor is transferred to this function and closed on every path.
/// Input pointers must reference the declared number of readable bytes.
/// The report and output pointers must reference their declared writable
/// buffers. Output buffers must not overlap one another or input buffers.
#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_control_metadata_extract_from_pfs0_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_len: usize,
    title_keys: *const u8,
    title_keys_len: usize,
    metadata_filesystem_index: u64,
    language_preferences: *const u32,
    language_preference_count: usize,
    title_out: *mut u8,
    title_capacity: usize,
    publisher_out: *mut u8,
    publisher_capacity: usize,
    display_version_out: *mut u8,
    display_version_capacity: usize,
    icon_out: *mut u8,
    icon_capacity: usize,
    report: *mut PeanutsControlMetadataReportFfi,
) -> i32 {
    use std::{fs::File, os::fd::FromRawFd};
    use crate::package::{FileSource, ReadAt};

    if owned_fd < 0 {
        if let Some(output) = unsafe { report.as_mut() } {
            *output = PeanutsControlMetadataReportFfi {
                abi_version: CONTROL_METADATA_ABI_VERSION,
                status: CONTROL_METADATA_INVALID_FD,
                ..Default::default()
            };
        }
        return CONTROL_METADATA_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output) = (unsafe { report.as_mut() }) else {
        drop(file);
        return CONTROL_METADATA_INVALID_ARGUMENT;
    };
    *output = PeanutsControlMetadataReportFfi {
        abi_version: CONTROL_METADATA_ABI_VERSION,
        status: CONTROL_METADATA_SOURCE_OPEN_FAILED,
        ..Default::default()
    };

    const MAX_KEY_INPUT_BYTES: usize = 1024 * 1024;
    if prod_keys.is_null() || prod_keys_len == 0 || prod_keys_len > MAX_KEY_INPUT_BYTES
        || (title_keys.is_null() && title_keys_len != 0)
        || title_keys_len > MAX_KEY_INPUT_BYTES
        || language_preference_count > NACP_LANGUAGE_COUNT
        || (language_preferences.is_null() && language_preference_count != 0)
        || title_capacity > 4096
        || publisher_capacity > 2048
        || display_version_capacity > 256
        || icon_capacity > MAX_CONTROL_ICON_BYTES
        || (title_out.is_null() && title_capacity != 0)
        || (publisher_out.is_null() && publisher_capacity != 0)
        || (display_version_out.is_null() && display_version_capacity != 0)
        || (icon_out.is_null() && icon_capacity != 0)
    {
        output.status = CONTROL_METADATA_INVALID_ARGUMENT;
        drop(file);
        return output.status;
    }

    let prod_keys_slice = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_len) };
    let title_keys_slice = if title_keys_len == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_len) })
    };

    let mut preferences = Vec::new();
    if preferences.try_reserve_exact(language_preference_count).is_err() {
        output.status = CONTROL_METADATA_INVALID_ARGUMENT;
        drop(file);
        return output.status;
    }
    if language_preference_count == 0 {
        preferences.push(NacpLanguage::AmericanEnglish);
    } else {
        let raw = unsafe {
            core::slice::from_raw_parts(language_preferences, language_preference_count)
        };
        for &index in raw {
            let Some(language) = NacpLanguage::from_index(index) else {
                output.status = CONTROL_METADATA_INVALID_ARGUMENT;
                drop(file);
                return output.status;
            };
            if !preferences.contains(&language) {
                preferences.push(language);
            }
        }
    }

    let source = match FileSource::from_file(file) {
        Ok(source) => Arc::new(source),
        Err(_) => {
            output.status = CONTROL_METADATA_SOURCE_OPEN_FAILED;
            return output.status;
        }
    };
    let source: Arc<dyn ReadAt + Send + Sync> = source;
    let metadata = match extract_base_control_library_metadata_from_owned_pfs0(
        source,
        prod_keys_slice,
        title_keys_slice,
        metadata_filesystem_index as usize,
        &preferences,
        None,
    ) {
        Ok(metadata) => metadata,
        Err(_) => {
            output.status = CONTROL_METADATA_EXTRACTION_FAILED;
            return output.status;
        }
    };

    let title_bytes = metadata.title.as_bytes();
    let publisher_bytes = metadata.publisher.as_bytes();
    let version_bytes = metadata.display_version.as_bytes();
    let icon_bytes = metadata.icon_bytes.as_slice();
    output.title_id = metadata.title_id;
    output.title_version = metadata.title_version;
    output.language = metadata.language as u32;
    output.title_len = match u32::try_from(title_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.publisher_len = match u32::try_from(publisher_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.display_version_len = match u32::try_from(version_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.icon_len = match u32::try_from(icon_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };

    let buffers_fit = title_bytes.len() <= title_capacity
        && publisher_bytes.len() <= publisher_capacity
        && version_bytes.len() <= display_version_capacity
        && icon_bytes.len() <= icon_capacity;
    let buffers_valid = (title_bytes.is_empty() || !title_out.is_null())
        && (publisher_bytes.is_empty() || !publisher_out.is_null())
        && (version_bytes.is_empty() || !display_version_out.is_null())
        && (icon_bytes.is_empty() || !icon_out.is_null());
    if !buffers_fit || !buffers_valid {
        output.status = CONTROL_METADATA_BUFFER_TOO_SMALL;
        return output.status;
    }

    unsafe {
        if !title_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(title_bytes.as_ptr(), title_out, title_bytes.len());
        }
        if !publisher_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(
                publisher_bytes.as_ptr(), publisher_out, publisher_bytes.len()
            );
        }
        if !version_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(
                version_bytes.as_ptr(), display_version_out, version_bytes.len()
            );
        }
        if !icon_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(icon_bytes.as_ptr(), icon_out, icon_bytes.len());
        }
    }
    output.status = CONTROL_METADATA_OK;
    output.status
}

#[cfg(unix)]
#[no_mangle]
pub unsafe extern "C" fn peanuts_control_metadata_extract_from_xci_owned_fd(
    owned_fd: i32,
    prod_keys: *const u8,
    prod_keys_len: usize,
    title_keys: *const u8,
    title_keys_len: usize,
    metadata_filesystem_index: u64,
    language_preferences: *const u32,
    language_preference_count: usize,
    title_out: *mut u8,
    title_capacity: usize,
    publisher_out: *mut u8,
    publisher_capacity: usize,
    display_version_out: *mut u8,
    display_version_capacity: usize,
    icon_out: *mut u8,
    icon_capacity: usize,
    report: *mut PeanutsControlMetadataReportFfi,
) -> i32 {
    use std::{fs::File, os::fd::FromRawFd};
    use crate::package::{FileSource, ReadAt};

    if owned_fd < 0 {
        if let Some(output) = unsafe { report.as_mut() } {
            *output = PeanutsControlMetadataReportFfi {
                abi_version: CONTROL_METADATA_ABI_VERSION,
                status: CONTROL_METADATA_INVALID_FD,
                ..Default::default()
            };
        }
        return CONTROL_METADATA_INVALID_FD;
    }

    let file = unsafe { File::from_raw_fd(owned_fd) };
    let Some(output) = (unsafe { report.as_mut() }) else {
        drop(file);
        return CONTROL_METADATA_INVALID_ARGUMENT;
    };
    *output = PeanutsControlMetadataReportFfi {
        abi_version: CONTROL_METADATA_ABI_VERSION,
        status: CONTROL_METADATA_SOURCE_OPEN_FAILED,
        ..Default::default()
    };

    const MAX_KEY_INPUT_BYTES: usize = 1024 * 1024;
    if prod_keys.is_null() || prod_keys_len == 0 || prod_keys_len > MAX_KEY_INPUT_BYTES
        || (title_keys.is_null() && title_keys_len != 0)
        || title_keys_len > MAX_KEY_INPUT_BYTES
        || language_preference_count > NACP_LANGUAGE_COUNT
        || (language_preferences.is_null() && language_preference_count != 0)
        || title_capacity > 4096
        || publisher_capacity > 2048
        || display_version_capacity > 256
        || icon_capacity > MAX_CONTROL_ICON_BYTES
        || (title_out.is_null() && title_capacity != 0)
        || (publisher_out.is_null() && publisher_capacity != 0)
        || (display_version_out.is_null() && display_version_capacity != 0)
        || (icon_out.is_null() && icon_capacity != 0)
    {
        output.status = CONTROL_METADATA_INVALID_ARGUMENT;
        drop(file);
        return output.status;
    }

    let prod_keys_slice = unsafe { core::slice::from_raw_parts(prod_keys, prod_keys_len) };
    let title_keys_slice = if title_keys_len == 0 {
        None
    } else {
        Some(unsafe { core::slice::from_raw_parts(title_keys, title_keys_len) })
    };

    let mut preferences = Vec::new();
    if preferences.try_reserve_exact(language_preference_count).is_err() {
        output.status = CONTROL_METADATA_INVALID_ARGUMENT;
        drop(file);
        return output.status;
    }
    if language_preference_count == 0 {
        preferences.push(NacpLanguage::AmericanEnglish);
    } else {
        let raw = unsafe {
            core::slice::from_raw_parts(language_preferences, language_preference_count)
        };
        for &index in raw {
            let Some(language) = NacpLanguage::from_index(index) else {
                output.status = CONTROL_METADATA_INVALID_ARGUMENT;
                drop(file);
                return output.status;
            };
            if !preferences.contains(&language) {
                preferences.push(language);
            }
        }
    }

    let source = match FileSource::from_file(file) {
        Ok(source) => Arc::new(source),
        Err(_) => {
            output.status = CONTROL_METADATA_SOURCE_OPEN_FAILED;
            return output.status;
        }
    };
    let source: Arc<dyn ReadAt + Send + Sync> = source;
    let metadata = match extract_base_control_library_metadata_from_owned_xci(
        source,
        prod_keys_slice,
        title_keys_slice,
        metadata_filesystem_index as usize,
        &preferences,
        None,
    ) {
        Ok(metadata) => metadata,
        Err(_) => {
            output.status = CONTROL_METADATA_EXTRACTION_FAILED;
            return output.status;
        }
    };

    let title_bytes = metadata.title.as_bytes();
    let publisher_bytes = metadata.publisher.as_bytes();
    let version_bytes = metadata.display_version.as_bytes();
    let icon_bytes = metadata.icon_bytes.as_slice();
    output.title_id = metadata.title_id;
    output.title_version = metadata.title_version;
    output.language = metadata.language as u32;
    output.title_len = match u32::try_from(title_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.publisher_len = match u32::try_from(publisher_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.display_version_len = match u32::try_from(version_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };
    output.icon_len = match u32::try_from(icon_bytes.len()) {
        Ok(value) => value,
        Err(_) => { output.status = CONTROL_METADATA_EXTRACTION_FAILED; return output.status; }
    };

    let buffers_fit = title_bytes.len() <= title_capacity
        && publisher_bytes.len() <= publisher_capacity
        && version_bytes.len() <= display_version_capacity
        && icon_bytes.len() <= icon_capacity;
    let buffers_valid = (title_bytes.is_empty() || !title_out.is_null())
        && (publisher_bytes.is_empty() || !publisher_out.is_null())
        && (version_bytes.is_empty() || !display_version_out.is_null())
        && (icon_bytes.is_empty() || !icon_out.is_null());
    if !buffers_fit || !buffers_valid {
        output.status = CONTROL_METADATA_BUFFER_TOO_SMALL;
        return output.status;
    }

    unsafe {
        if !title_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(title_bytes.as_ptr(), title_out, title_bytes.len());
        }
        if !publisher_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(
                publisher_bytes.as_ptr(), publisher_out, publisher_bytes.len()
            );
        }
        if !version_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(
                version_bytes.as_ptr(), display_version_out, version_bytes.len()
            );
        }
        if !icon_bytes.is_empty() {
            core::ptr::copy_nonoverlapping(icon_bytes.as_ptr(), icon_out, icon_bytes.len());
        }
    }
    output.status = CONTROL_METADATA_OK;
    output.status
}


pub const fn abi_self_check() -> bool {
    NACP_SIZE == 0x4000
        && NACP_LANGUAGE_COUNT * NACP_LANGUAGE_ENTRY_SIZE == 0x3000
        && NACP_DISPLAY_VERSION_OFFSET + NACP_DISPLAY_VERSION_BYTES <= NACP_SIZE
        && CONTROL_METADATA_ABI_VERSION == 1
        && core::mem::size_of::<PeanutsControlMetadataReportFfi>() == 40
        && matches!(NacpLanguage::from_index(15), Some(NacpLanguage::BrazilianPortuguese))
        && matches!(NacpLanguage::from_index(16), None)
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
    fn icon_cache_round_trips_and_binds_title_and_language() {
        let root = std::env::temp_dir().join(format!("peanuts-icon-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let icon = b"\x89PNG\r\n\x1a\nsmall-test-icon";
        store_cached_icon(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::AmericanEnglish, icon).unwrap();
        assert_eq!(load_cached_icon(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::AmericanEnglish).unwrap().unwrap(), icon);
        assert!(load_cached_icon(&root, 0x0100_0000_0000_0001, 7, NacpLanguage::AmericanEnglish).unwrap().is_none());
        assert!(load_cached_icon(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::Japanese).unwrap().is_none());
        assert!(load_cached_icon(&root, 0x0100_0000_0000_0000, 8, NacpLanguage::AmericanEnglish).unwrap().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn icon_cache_rejects_corrupt_payload() {
        let root = std::env::temp_dir().join(format!("peanuts-icon-cache-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let icon = b"\x89PNG\r\n\x1a\nsmall-test-icon";
        store_cached_icon(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::AmericanEnglish, icon).unwrap();
        let path = icon_cache_path(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::AmericanEnglish);
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 0x80;
        std::fs::write(&path, bytes).unwrap();
        assert!(load_cached_icon(&root, 0x0100_0000_0000_0000, 7, NacpLanguage::AmericanEnglish).unwrap().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recognizes_only_png_and_jpeg_signatures() {
        assert!(is_supported_icon(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_supported_icon(&[0xff, 0xd8, 0xff, 0]));
        assert!(!is_supported_icon(b"not an image"));
    }
}
