//! CNMT-to-package catalog reconciliation in Rust.
//!
//! The reconciler compares bounded metadata (content IDs and declared sizes).
//! A separate streamed SHA-256 pass can verify each complete NCA payload against
//! its CNMT hash without materializing the entry in memory. Neither operation
//! authenticates NCA signatures or decrypts content.

use core::{mem, ptr, slice};
use std::collections::HashMap;

use crate::{
    cnmt_title_loader::VerifiedCnmt,
    package::{
        pfs0::{Pfs0Archive, Pfs0EntrySource, Pfs0Error},
        xci::{XciContentSource, XciError, XciInspection},
        ReadAt, SourceReadError,
    },
    sha256::Sha256,
};

pub const CATALOG_OK: i32 = 0;
pub const CATALOG_INVALID_INPUT: i32 = 1;
pub const CATALOG_INVALID_RECORD_SIZE: i32 = 2;
pub const CATALOG_DUPLICATE_CONTENT_RECORD: i32 = 3;
pub const CATALOG_CONTENT_NOT_FOUND: i32 = 4;
pub const CATALOG_DUPLICATE_PACKAGE_ENTRY: i32 = 5;
pub const CATALOG_CONTENT_SIZE_MISMATCH: i32 = 6;
pub const CATALOG_ALLOCATION_FAILURE: i32 = 7;

pub const CATALOG_MAXIMUM_PACKAGE_ENTRIES: usize = 65_536;
pub const CATALOG_MAXIMUM_CONTENT_RECORDS: usize = 4_096;
pub const CATALOG_NCA_NAME_BYTES: usize = 36;
pub const CATALOG_MAXIMUM_CONTENT_SIZE: u64 = 0xFF_FFFF_FFFF;
pub const DEFAULT_NCA_CONTENT_HASH_CHUNK_BYTES: usize = crate::package::PREFERRED_STORAGE_IO_CHUNK_BYTES;
pub const MAXIMUM_NCA_CONTENT_HASH_CHUNK_BYTES: usize = 1024 * 1024;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PackageEntryFfi {
    pub name: *const u8,
    pub name_bytes: usize,
    pub size: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CatalogResultFfi {
    pub error: i32,
    pub reserved: u32,
    pub failing_record_index: usize,
    pub content_record_count: usize,
    pub matched_content_record_count: usize,
}

#[derive(Clone, Copy)]
struct ContentState {
    first_record_index: usize,
    package_entry_size: Option<u64>,
    duplicate_package_entry: bool,
}

fn hex_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

fn decode_canonical_nca_name(name: &[u8]) -> Option<[u8; 16]> {
    if name.len() != CATALOG_NCA_NAME_BYTES || &name[32..] != b".nca" {
        return None;
    }
    let mut content_id = [0u8; 16];
    for index in 0..16 {
        let high = hex_nibble(name[index * 2])?;
        let low = hex_nibble(name[index * 2 + 1])?;
        content_id[index] = (high << 4) | low;
    }
    Some(content_id)
}

/// Returns true only for the canonical lower-case 32-hex-digit NCA filename
/// used by CNMT content IDs in NSP PFS0 and XCI secure HFS0 entries.
pub fn is_canonical_nca_entry_name(name: &str) -> bool {
    decode_canonical_nca_name(name.as_bytes()).is_some()
}

pub fn make_nca_entry_name(content_id: &[u8; 16], output: &mut [u8; 36]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (index, value) in content_id.iter().copied().enumerate() {
        output[index * 2] = HEX[(value >> 4) as usize];
        output[index * 2 + 1] = HEX[(value & 0x0f) as usize];
    }
    output[32..].copy_from_slice(b".nca");
}

fn verify_catalog(
    package_entries: &[PackageEntryFfi],
    content_records: &[crate::cnmt::CnmtContentRecordFfi],
) -> CatalogResultFfi {
    let mut result = CatalogResultFfi {
        content_record_count: content_records.len(),
        failing_record_index: usize::MAX,
        ..CatalogResultFfi::default()
    };

    if package_entries.len() > CATALOG_MAXIMUM_PACKAGE_ENTRIES
        || content_records.len() > CATALOG_MAXIMUM_CONTENT_RECORDS
    {
        result.error = CATALOG_INVALID_INPUT;
        return result;
    }

    // Build only the lookup entries requested by CNMT, not a duplicate index
    // of every package NCA. This caps the main table at 4,096 compact keys even
    // when an NSP/XCI contains the maximum 65,536 archive entries.
    let mut content_by_id: HashMap<[u8; 16], ContentState> = HashMap::new();
    if content_by_id.try_reserve(content_records.len()).is_err() {
        result.error = CATALOG_ALLOCATION_FAILURE;
        return result;
    }

    for (index, record) in content_records.iter().enumerate() {
        match content_by_id.entry(record.content_id) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(ContentState {
                    first_record_index: index,
                    package_entry_size: None,
                    duplicate_package_entry: false,
                });
            }
            std::collections::hash_map::Entry::Occupied(_) => {}
        }
    }

    // Walk package names once. Unreferenced NCAs never enter a Rust container.
    // The lookup owns only IDs already present in the bounded CNMT table.
    for entry in package_entries {
        if entry.size == 0 || entry.name_bytes != CATALOG_NCA_NAME_BYTES {
            continue;
        }
        if entry.name.is_null() {
            result.error = CATALOG_INVALID_INPUT;
            return result;
        }
        // SAFETY: the caller guarantees each descriptor's name pointer
        // references 36 readable bytes for this synchronous call.
        let name = unsafe { slice::from_raw_parts(entry.name, CATALOG_NCA_NAME_BYTES) };
        let Some(content_id) = decode_canonical_nca_name(name) else {
            continue;
        };
        let Some(content_state) = content_by_id.get_mut(&content_id) else {
            continue;
        };

        if content_state.package_entry_size.is_some() {
            content_state.duplicate_package_entry = true;
        } else {
            content_state.package_entry_size = Some(entry.size);
        }
    }

    // Preserve the original error precedence: validate each CNMT record in
    // record order, checking its size before duplicate IDs, package duplicates,
    // and size mismatches. Earlier successful matches remain visible on failure.
    for (index, record) in content_records.iter().enumerate() {
        if record.size == 0 || record.size > CATALOG_MAXIMUM_CONTENT_SIZE {
            result.error = CATALOG_INVALID_RECORD_SIZE;
            result.failing_record_index = index;
            return result;
        }

        let Some(content_state) = content_by_id.get(&record.content_id) else {
            result.error = CATALOG_INVALID_INPUT;
            result.failing_record_index = index;
            return result;
        };
        if content_state.first_record_index != index {
            result.error = CATALOG_DUPLICATE_CONTENT_RECORD;
            result.failing_record_index = index;
            return result;
        }
        let Some(package_size) = content_state.package_entry_size else {
            result.error = CATALOG_CONTENT_NOT_FOUND;
            result.failing_record_index = index;
            return result;
        };
        if content_state.duplicate_package_entry {
            result.error = CATALOG_DUPLICATE_PACKAGE_ENTRY;
            result.failing_record_index = index;
            return result;
        }
        if package_size != record.size {
            result.error = CATALOG_CONTENT_SIZE_MISMATCH;
            result.failing_record_index = index;
            return result;
        }

        result.matched_content_record_count += 1;
    }

    result
}

/// Errors produced when reconciling a digest-verified CNMT against a parsed
/// package archive. Record-index variants identify the first invalid CNMT row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogValidationError {
    UnverifiedCnmt,
    MetadataRecordCountMismatch,
    TooManyPackageEntries,
    TooManyContentRecords,
    InvalidRecordSize { record_index: usize },
    DuplicateContentRecord { record_index: usize },
    ContentNotFound { record_index: usize },
    DuplicatePackageEntry { record_index: usize },
    ContentSizeMismatch {
        record_index: usize,
        expected: u64,
        actual: u64,
    },
    AllocationFailure,
    PackageSource(Pfs0Error),
    XciSource(XciError),
    PackageEntryChanged,
}

/// One CNMT content record matched to its canonical NCA package entry.
/// package_entry_index indexes the immutable metadata snapshot owned by the
/// Pfs0Archive; open_entry revalidates the source before returning a view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPackageContentEntry {
    pub record_index: usize,
    pub content_id: [u8; 16],
    pub expected_hash: [u8; 32],
    pub package_entry_index: usize,
    pub size: u64,
}

/// Fully reconciled content metadata for one digest-verified CNMT and one
/// PFS0 package. Entries are emitted in CNMT order, not package order.
/// Actual NCA payload hashes are checked separately by verify_nca_content_hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPackageCatalog {
    entries: Vec<VerifiedPackageContentEntry>,
}

impl VerifiedPackageCatalog {
    pub fn entries(&self) -> &[VerifiedPackageContentEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn find_content(&self, content_id: &[u8; 16]) -> Option<&VerifiedPackageContentEntry> {
        self.entries.iter().find(|entry| &entry.content_id == content_id)
    }

    /// Opens a previously reconciled NCA entry as a bounded random-access view.
    /// The package entry name, content ID and file size are checked again, and
    /// Pfs0Archive::entry_source rechecks the underlying source identity.
    pub fn open_entry<'source>(
        &self,
        package: &Pfs0Archive<'source>,
        content_id: &[u8; 16],
    ) -> Result<Pfs0EntrySource<'source>, CatalogValidationError> {
        let matched = self
            .find_content(content_id)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;
        let entry = package
            .entries()
            .get(matched.package_entry_index)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;

        if entry.size != matched.size
            || decode_canonical_nca_name(entry.name.as_bytes()) != Some(matched.content_id)
        {
            return Err(CatalogValidationError::PackageEntryChanged);
        }

        package
            .entry_source(&entry.name)
            .map_err(CatalogValidationError::PackageSource)
    }

    /// Opens a catalogued NCA entry from the XCI secure HFS0 partition.
    /// The immutable metadata snapshot is rechecked before returning a view.
    pub fn open_xci_entry<'source>(
        &self,
        package: &XciInspection<'source>,
        content_id: &[u8; 16],
    ) -> Result<XciContentSource<'source>, CatalogValidationError> {
        let matched = self.find_content(content_id)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;
        let entry = package.secure_entries.get(matched.package_entry_index)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;
        if entry.size != matched.size
            || decode_canonical_nca_name(entry.name.as_bytes()) != Some(matched.content_id)
        {
            return Err(CatalogValidationError::PackageEntryChanged);
        }
        package.content_source(&entry.name).map_err(CatalogValidationError::XciSource)
    }

    /// Uses a bounded 1 MiB default for sequential NCA hashing. This is a
    /// memory/I/O policy chosen for UFS-backed package reads, not a measured
    /// speedup claim for any specific Android device.
    pub fn verify_nca_content_hash_default<'source>(
        &self,
        package: &Pfs0Archive<'source>,
        content_id: &[u8; 16],
    ) -> Result<CnmtHashMatchedNcaEntry<'source>, NcaContentHashError> {
        self.verify_nca_content_hash(
            package,
            content_id,
            DEFAULT_NCA_CONTENT_HASH_CHUNK_BYTES,
        )
    }

    /// Hashes every byte of a catalogued NCA entry against the matching CNMT
    /// content record. Reads are streamed through one reusable bounded buffer;
    /// the full NCA is never materialized in memory.
    pub fn verify_nca_content_hash<'source>(
        &self,
        package: &Pfs0Archive<'source>,
        content_id: &[u8; 16],
        chunk_bytes: usize,
    ) -> Result<CnmtHashMatchedNcaEntry<'source>, NcaContentHashError> {
        if chunk_bytes == 0 || chunk_bytes > MAXIMUM_NCA_CONTENT_HASH_CHUNK_BYTES {
            return Err(NcaContentHashError::InvalidChunkSize);
        }

        let matched = self
            .find_content(content_id)
            .ok_or(NcaContentHashError::Catalog(
                CatalogValidationError::PackageEntryChanged,
            ))?;
        let source = self
            .open_entry(package, content_id)
            .map_err(NcaContentHashError::Catalog)?;

        // Pfs0EntrySource::len returns zero for a stale source. Each
        // positional read uses ReadAt::read_exact_at, which validates backing
        // identity before and after I/O; avoid duplicate metadata queries
        // around every bounded sequential hash chunk.
        let source_size = source.len();
        if source_size == 0 {
            return Err(NcaContentHashError::SourceChanged);
        }
        if source_size != matched.size {
            return Err(NcaContentHashError::Catalog(
                CatalogValidationError::PackageEntryChanged,
            ));
        }

        let buffer_size = usize::try_from(source_size.min(chunk_bytes as u64))
            .map_err(|_| NcaContentHashError::AllocationFailure)?;
        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(buffer_size)
            .map_err(|_| NcaContentHashError::AllocationFailure)?;
        buffer.resize(buffer_size, 0);

        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        while offset < source_size {
            // Pfs0EntrySource::read_at delegates to the wrapped ReadAt exact
            // read, which verifies source identity before and after the I/O.
            // A separate stat here would duplicate that check for every 1 MiB
            // UFS read without closing an additional race window.
            let amount = usize::try_from((source_size - offset).min(chunk_bytes as u64))
                .map_err(|_| NcaContentHashError::AllocationFailure)?;
            source
                .read_at(offset, &mut buffer[..amount])
                .map_err(|error| match error {
                    SourceReadError::SourceChanged => NcaContentHashError::SourceChanged,
                    other => NcaContentHashError::SourceRead(other),
                })?;
            hasher.update(&buffer[..amount]);
            offset = offset
                .checked_add(amount as u64)
                .ok_or(NcaContentHashError::SourceChanged)?;
        }

        if !source.is_stable() {
            return Err(NcaContentHashError::SourceChanged);
        }

        let actual_hash = hasher.finalize();
        if !constant_time_hash_equal(&matched.expected_hash, &actual_hash) {
            return Err(NcaContentHashError::HashMismatch {
                expected: matched.expected_hash,
                actual: actual_hash,
            });
        }

        Ok(CnmtHashMatchedNcaEntry {
            source: PackageNcaSource::Pfs0(source),
            content_id: matched.content_id,
            size: matched.size,
            expected_hash: matched.expected_hash,
        })
    }
}

    /// Stream-verify a complete XCI secure-partition NCA against its CNMT hash.
    pub fn verify_xci_nca_content_hash_default<'source>(
        &self,
        package: &XciInspection<'source>,
        content_id: &[u8; 16],
    ) -> Result<CnmtHashMatchedNcaEntry<'source>, NcaContentHashError> {
        self.verify_xci_nca_content_hash(
            package, content_id, DEFAULT_NCA_CONTENT_HASH_CHUNK_BYTES,
        )
    }

    pub fn verify_xci_nca_content_hash<'source>(
        &self,
        package: &XciInspection<'source>,
        content_id: &[u8; 16],
        chunk_bytes: usize,
    ) -> Result<CnmtHashMatchedNcaEntry<'source>, NcaContentHashError> {
        if chunk_bytes == 0 || chunk_bytes > MAXIMUM_NCA_CONTENT_HASH_CHUNK_BYTES {
            return Err(NcaContentHashError::InvalidChunkSize);
        }
        let matched = self.find_content(content_id).ok_or(
            NcaContentHashError::Catalog(CatalogValidationError::PackageEntryChanged),
        )?;
        let source = self.open_xci_entry(package, content_id)
            .map_err(NcaContentHashError::Catalog)?;
        let source_size = source.len();
        if source_size == 0 || source_size != matched.size {
            return Err(NcaContentHashError::SourceChanged);
        }
        let buffer_size = usize::try_from(source_size.min(chunk_bytes as u64))
            .map_err(|_| NcaContentHashError::AllocationFailure)?;
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(buffer_size)
            .map_err(|_| NcaContentHashError::AllocationFailure)?;
        buffer.resize(buffer_size, 0);
        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        while offset < source_size {
            let amount = usize::try_from((source_size - offset).min(chunk_bytes as u64))
                .map_err(|_| NcaContentHashError::AllocationFailure)?;
            source.read_at(offset, &mut buffer[..amount])
                .map_err(|error| match error {
                    SourceReadError::SourceChanged => NcaContentHashError::SourceChanged,
                    other => NcaContentHashError::SourceRead(other),
                })?;
            hasher.update(&buffer[..amount]);
            offset = offset.checked_add(amount as u64)
                .ok_or(NcaContentHashError::SourceChanged)?;
        }
        if !source.is_stable() {
            return Err(NcaContentHashError::SourceChanged);
        }
        let actual_hash = hasher.finalize();
        if !constant_time_hash_equal(&matched.expected_hash, &actual_hash) {
            return Err(NcaContentHashError::HashMismatch {
                expected: matched.expected_hash, actual: actual_hash,
            });
        }
        Ok(CnmtHashMatchedNcaEntry {
            source: PackageNcaSource::Xci(source),
            content_id: matched.content_id,
            size: matched.size,
            expected_hash: matched.expected_hash,
        })
    }
}

/// Errors while checking the complete NCA entry against its CNMT SHA-256.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NcaContentHashError {
    Catalog(CatalogValidationError),
    InvalidChunkSize,
    AllocationFailure,
    SourceChanged,
    SourceRead(SourceReadError),
    HashMismatch {
        expected: [u8; 32],
        actual: [u8; 32],
    },
}

/// An NCA entry whose complete bytes matched the SHA-256 stored in its
/// digest-verified CNMT record. This proves hash consistency only: it does not
/// establish the authenticity of the CNMT/NCA signatures or decrypt content.
#[derive(Clone, Copy)]
enum PackageNcaSource<'source> {
    Pfs0(Pfs0EntrySource<'source>),
    Xci(XciContentSource<'source>),
}

impl ReadAt for PackageNcaSource<'_> {
    fn len(&self) -> u64 {
        match self {
            Self::Pfs0(source) => source.len(),
            Self::Xci(source) => source.len(),
        }
    }
    fn is_stable(&self) -> bool {
        match self {
            Self::Pfs0(source) => source.is_stable(),
            Self::Xci(source) => source.is_stable(),
        }
    }
    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        match self {
            Self::Pfs0(source) => source.read_at(offset, output),
            Self::Xci(source) => source.read_at(offset, output),
        }
    }
    fn read_exact_at(
        &self, offset: u64, output: &mut [u8], expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        match self {
            Self::Pfs0(source) => source.read_exact_at(offset, output, expected_source_len),
            Self::Xci(source) => source.read_exact_at(offset, output, expected_source_len),
        }
    }
}

#[derive(Clone, Copy)]
pub struct CnmtHashMatchedNcaEntry<'source> {
    source: PackageNcaSource<'source>,
    content_id: [u8; 16],
    size: u64,
    expected_hash: [u8; 32],
}

impl CnmtHashMatchedNcaEntry<'_> {
    pub fn content_id(&self) -> &[u8; 16] {
        &self.content_id
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn expected_hash(&self) -> &[u8; 32] {
        &self.expected_hash
    }

    /// Read a bounded range from the matched NCA. The underlying PFS0 source
    /// rechecks its immutable-source identity for every read.
    pub fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        self.source.read_at(offset, output)
    }

    pub fn is_stable(&self) -> bool {
        self.source.is_stable()
    }
}

impl ReadAt for CnmtHashMatchedNcaEntry<'_> {
    fn len(&self) -> u64 {
        self.source.len()
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable()
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        self.source.read_at(offset, output)
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.size {
            return Err(SourceReadError::SourceChanged);
        }
        self.source.read_exact_at(offset, output, self.size)
    }
}

fn constant_time_hash_equal(expected: &[u8; 32], actual: &[u8; 32]) -> bool {
    let mut difference = 0u8;
    for index in 0..32 {
        difference |= expected[index] ^ actual[index];
    }
    difference == 0
}

#[derive(Clone, Copy)]
struct SafeContentState {
    first_record_index: usize,
    package_entry_index: Option<usize>,
    duplicate_package_entry: bool,
}

/// Reconciles all content rows from a digest-verified CNMT against the NCA
/// entries in a parsed outer PFS0 archive. No NCA payload bytes are read here.
/// The result contains only indices and declared sizes; use open_entry to
/// obtain a bounded source after the package source is revalidated.
pub fn reconcile_verified_cnmt_with_pfs0(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
) -> Result<VerifiedPackageCatalog, CatalogValidationError> {
    if cnmt.summary().trailing_digest_present != 1 || cnmt.summary().trailing_digest_verified != 1 {
        return Err(CatalogValidationError::UnverifiedCnmt);
    }

    if cnmt.content_records().len() != cnmt.summary().content_count {
        return Err(CatalogValidationError::MetadataRecordCountMismatch);
    }

    let package_entries = package.entries();
    if package_entries.len() > CATALOG_MAXIMUM_PACKAGE_ENTRIES {
        return Err(CatalogValidationError::TooManyPackageEntries);
    }
    if cnmt.content_records().len() > CATALOG_MAXIMUM_CONTENT_RECORDS {
        return Err(CatalogValidationError::TooManyContentRecords);
    }

    let mut content_by_id: HashMap<[u8; 16], SafeContentState> = HashMap::new();
    content_by_id
        .try_reserve(cnmt.content_records().len())
        .map_err(|_| CatalogValidationError::AllocationFailure)?;

    for (index, record) in cnmt.content_records().iter().enumerate() {
        content_by_id.entry(record.content_id).or_insert(SafeContentState {
            first_record_index: index,
            package_entry_index: None,
            duplicate_package_entry: false,
        });
    }

    for (entry_index, entry) in package_entries.iter().enumerate() {
        if entry.size == 0 || entry.name.len() != CATALOG_NCA_NAME_BYTES {
            continue;
        }
        let Some(content_id) = decode_canonical_nca_name(entry.name.as_bytes()) else {
            continue;
        };
        let Some(state) = content_by_id.get_mut(&content_id) else {
            continue;
        };

        if state.package_entry_index.is_some() {
            state.duplicate_package_entry = true;
        } else {
            state.package_entry_index = Some(entry_index);
        }
    }

    let mut verified_entries = Vec::new();
    verified_entries
        .try_reserve_exact(cnmt.content_records().len())
        .map_err(|_| CatalogValidationError::AllocationFailure)?;

    for (record_index, record) in cnmt.content_records().iter().enumerate() {
        if record.size == 0 || record.size > CATALOG_MAXIMUM_CONTENT_SIZE {
            return Err(CatalogValidationError::InvalidRecordSize { record_index });
        }

        let state = content_by_id
            .get(&record.content_id)
            .ok_or(CatalogValidationError::ContentNotFound { record_index })?;
        if state.first_record_index != record_index {
            return Err(CatalogValidationError::DuplicateContentRecord { record_index });
        }

        let package_entry_index = state
            .package_entry_index
            .ok_or(CatalogValidationError::ContentNotFound { record_index })?;
        if state.duplicate_package_entry {
            return Err(CatalogValidationError::DuplicatePackageEntry { record_index });
        }

        let entry = package_entries
            .get(package_entry_index)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;
        if entry.size != record.size {
            return Err(CatalogValidationError::ContentSizeMismatch {
                record_index,
                expected: record.size,
                actual: entry.size,
            });
        }

        // Validate that this exact source can still produce a bounded view.
        package
            .entry_source(&entry.name)
            .map_err(CatalogValidationError::PackageSource)?;

        verified_entries.push(VerifiedPackageContentEntry {
            record_index,
            content_id: record.content_id,
            expected_hash: record.hash,
            package_entry_index,
            size: record.size,
        });
    }

    Ok(VerifiedPackageCatalog {
        entries: verified_entries,
    })
}

/// Formats one 16-byte content ID as the canonical 32-hex-digit .nca name.
///
/// # Safety
/// Both pointers must be non-null and reference 16 readable input bytes and
/// 36 writable output bytes respectively. The regions must not overlap.
pub unsafe fn peanuts_cnmt_make_nca_entry_name(
    content_id: *const u8,
    output: *mut u8,
) -> i32 {
    if content_id.is_null() || output.is_null() {
        return CATALOG_INVALID_INPUT;
    }
    let input = unsafe { slice::from_raw_parts(content_id, 16) };
    let mut id = [0u8; 16];
    id.copy_from_slice(input);
    let mut name = [0u8; CATALOG_NCA_NAME_BYTES];
    make_nca_entry_name(&id, &mut name);
    unsafe {
        ptr::copy_nonoverlapping(name.as_ptr(), output, name.len());
    }
    CATALOG_OK
}

/// Reconciles the package NCA catalog against parsed CNMT content records.
///
/// # Safety
/// Non-null arrays must reference their declared number of initialized
/// descriptors/records. Each entry name must reference 36 readable bytes when
/// its declared length is 36. Output must be writable and must not alias any
/// input region. The function retains no pointer after returning.
pub unsafe fn peanuts_cnmt_verify_package_catalog(
    package_entries: *const PackageEntryFfi,
    package_entry_count: usize,
    content_records: *const crate::cnmt::CnmtContentRecordFfi,
    content_record_count: usize,
    output: *mut CatalogResultFfi,
) -> i32 {
    if output.is_null()
        || (package_entry_count != 0 && package_entries.is_null())
        || (content_record_count != 0 && content_records.is_null())
    {
        return CATALOG_INVALID_INPUT;
    }
    unsafe {
        ptr::write(
            output,
            CatalogResultFfi {
                error: CATALOG_INVALID_INPUT,
                reserved: 0,
                failing_record_index: usize::MAX,
                content_record_count: 0,
                matched_content_record_count: 0,
            },
        );
    }

    if package_entry_count > CATALOG_MAXIMUM_PACKAGE_ENTRIES
        || content_record_count > CATALOG_MAXIMUM_CONTENT_RECORDS
    {
        let invalid = CatalogResultFfi {
            error: CATALOG_INVALID_INPUT,
            reserved: 0,
            failing_record_index: usize::MAX,
            content_record_count,
            matched_content_record_count: 0,
        };
        unsafe { ptr::write(output, invalid) };
        return CATALOG_INVALID_INPUT;
    }

    let entries: &[PackageEntryFfi] = if package_entry_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(package_entries, package_entry_count) }
    };
    let records: &[crate::cnmt::CnmtContentRecordFfi] = if content_record_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(content_records, content_record_count) }
    };

    let result = verify_catalog(entries, records);
    unsafe { ptr::write(output, result) };
    result.error
}

/// Reconcile digest-verified CNMT records against XCI secure HFS0 NCA
/// entries. The XCI reader has already bounded and validated the secure index.
pub fn reconcile_verified_cnmt_with_xci(
    package: &XciInspection<'_>,
    cnmt: &VerifiedCnmt,
) -> Result<VerifiedPackageCatalog, CatalogValidationError> {
    if cnmt.summary().trailing_digest_present != 1
        || cnmt.summary().trailing_digest_verified != 1
    {
        return Err(CatalogValidationError::UnverifiedCnmt);
    }
    if cnmt.content_records().len() != cnmt.summary().content_count {
        return Err(CatalogValidationError::MetadataRecordCountMismatch);
    }
    if package.secure_entries.len() > CATALOG_MAXIMUM_PACKAGE_ENTRIES {
        return Err(CatalogValidationError::TooManyPackageEntries);
    }
    if cnmt.content_records().len() > CATALOG_MAXIMUM_CONTENT_RECORDS {
        return Err(CatalogValidationError::TooManyContentRecords);
    }

    let mut content_by_id: HashMap<[u8; 16], SafeContentState> = HashMap::new();
    content_by_id.try_reserve(cnmt.content_records().len())
        .map_err(|_| CatalogValidationError::AllocationFailure)?;
    for (index, record) in cnmt.content_records().iter().enumerate() {
        content_by_id.entry(record.content_id).or_insert(SafeContentState {
            first_record_index: index,
            package_entry_index: None,
            duplicate_package_entry: false,
        });
    }
    for (entry_index, entry) in package.secure_entries.iter().enumerate() {
        if entry.size == 0 || entry.name.len() != CATALOG_NCA_NAME_BYTES {
            continue;
        }
        let Some(content_id) = decode_canonical_nca_name(entry.name.as_bytes()) else {
            continue;
        };
        if let Some(state) = content_by_id.get_mut(&content_id) {
            if state.package_entry_index.is_some() {
                state.duplicate_package_entry = true;
            } else {
                state.package_entry_index = Some(entry_index);
            }
        }
    }

    let mut verified_entries = Vec::new();
    verified_entries.try_reserve_exact(cnmt.content_records().len())
        .map_err(|_| CatalogValidationError::AllocationFailure)?;
    for (record_index, record) in cnmt.content_records().iter().enumerate() {
        if record.size == 0 || record.size > CATALOG_MAXIMUM_CONTENT_SIZE {
            return Err(CatalogValidationError::InvalidRecordSize { record_index });
        }
        let state = content_by_id.get(&record.content_id)
            .ok_or(CatalogValidationError::ContentNotFound { record_index })?;
        if state.first_record_index != record_index {
            return Err(CatalogValidationError::DuplicateContentRecord { record_index });
        }
        let package_entry_index = state.package_entry_index
            .ok_or(CatalogValidationError::ContentNotFound { record_index })?;
        if state.duplicate_package_entry {
            return Err(CatalogValidationError::DuplicatePackageEntry { record_index });
        }
        let entry = package.secure_entries.get(package_entry_index)
            .ok_or(CatalogValidationError::PackageEntryChanged)?;
        if entry.size != record.size {
            return Err(CatalogValidationError::ContentSizeMismatch {
                record_index, expected: record.size, actual: entry.size,
            });
        }
        package.content_source(&entry.name)
            .map_err(CatalogValidationError::XciSource)?;
        verified_entries.push(VerifiedPackageContentEntry {
            record_index,
            content_id: record.content_id,
            expected_hash: record.hash,
            package_entry_index,
            size: entry.size,
        });
    }
    Ok(VerifiedPackageCatalog { entries: verified_entries })
}

pub fn abi_self_check() -> bool {
    mem::size_of::<PackageEntryFfi>() == 24
        && mem::size_of::<CatalogResultFfi>() == 32
}

const _: () = {
    assert!(mem::size_of::<PackageEntryFfi>() == 24);
    assert!(mem::size_of::<CatalogResultFfi>() == 32);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cnmt::CnmtContentRecordFfi,
        package::{pfs0::Pfs0Archive, ReadAt, SliceSource, SourceReadError},
        sha256,
    };

    fn content_id(seed: u8) -> [u8; 16] {
        let mut id = [0; 16];
        for (index, byte) in id.iter_mut().enumerate() {
            *byte = seed.wrapping_add(index as u8);
        }
        id
    }

    fn record(seed: u8, size: u64) -> CnmtContentRecordFfi {
        CnmtContentRecordFfi {
            content_id: content_id(seed),
            size,
            ..CnmtContentRecordFfi::default()
        }
    }

    fn record_with_hash(seed: u8, bytes: &[u8]) -> CnmtContentRecordFfi {
        let mut value = record(seed, bytes.len() as u64);
        value.hash = sha256::digest(bytes);
        value
    }

    fn entry(id: [u8; 16], size: u64) -> (Vec<u8>, PackageEntryFfi) {
        let mut name = vec![0; CATALOG_NCA_NAME_BYTES];
        make_nca_entry_name(&id, (&mut name[..]).try_into().unwrap());
        let descriptor = PackageEntryFfi {
            name: name.as_ptr(),
            name_bytes: name.len(),
            size,
        };
        (name, descriptor)
    }

    fn canonical_name(id: [u8; 16]) -> String {
        let mut name = [0u8; CATALOG_NCA_NAME_BYTES];
        make_nca_entry_name(&id, &mut name);
        String::from_utf8(name.to_vec()).unwrap()
    }

    fn verified_cnmt(records: Vec<CnmtContentRecordFfi>) -> VerifiedCnmt {
        VerifiedCnmt::from_parts_for_tests(
            crate::cnmt::CnmtSummaryFfi {
                content_count: records.len(),
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..crate::cnmt::CnmtSummaryFfi::default()
            },
            records,
            Vec::new(),
        )
    }

    fn make_pfs0(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let string_table_size: usize = entries.iter().map(|(name, _)| name.len() + 1).sum();
        let entry_table_size = entries.len() * 0x18;
        let data_offset = 0x10 + entry_table_size + string_table_size;
        let data_size: usize = entries.iter().map(|(_, bytes)| bytes.len()).sum();
        let mut archive = vec![0u8; data_offset + data_size];

        archive[..4].copy_from_slice(b"PFS0");
        archive[4..8].copy_from_slice(&(entries.len() as u32).to_le_bytes());
        archive[8..12].copy_from_slice(&(string_table_size as u32).to_le_bytes());

        let mut string_cursor = 0usize;
        let mut data_cursor = 0usize;
        for (index, (name, bytes)) in entries.iter().enumerate() {
            let raw = 0x10 + index * 0x18;
            archive[raw..raw + 8].copy_from_slice(&(data_cursor as u64).to_le_bytes());
            archive[raw + 8..raw + 16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            archive[raw + 16..raw + 20].copy_from_slice(&(string_cursor as u32).to_le_bytes());

            let strings_start = 0x10 + entry_table_size;
            archive[strings_start + string_cursor..strings_start + string_cursor + name.len()]
                .copy_from_slice(name.as_bytes());
            string_cursor += name.len() + 1;

            let payload_start = data_offset + data_cursor;
            archive[payload_start..payload_start + bytes.len()].copy_from_slice(bytes);
            data_cursor += bytes.len();
        }

        archive
    }


    #[test]
    fn makes_canonical_nca_name() {
        let id = core::array::from_fn(|index| index as u8);
        let mut name = [0; 36];
        make_nca_entry_name(&id, &mut name);
        assert_eq!(&name, b"000102030405060708090a0b0c0d0e0f.nca");
    }

    #[test]
    fn matches_catalog_entries_by_id_and_size() {
        let first = record(0x10, 0x1200);
        let second = record(0x40, 0x3400);
        let (first_name, first_entry) = entry(first.content_id, first.size);
        let (second_name, second_entry) = entry(second.content_id, second.size);
        let meta_name = b"0123456789abcdef0123456789abcdef.cnmt.nca";
        let meta_entry = PackageEntryFfi {
            name: meta_name.as_ptr(),
            name_bytes: meta_name.len(),
            size: 0x10000,
        };
        let entries = [first_entry, second_entry, meta_entry];
        let result = verify_catalog(&entries, &[first, second]);
        assert_eq!(result.error, CATALOG_OK);
        assert_eq!(result.content_record_count, 2);
        assert_eq!(result.matched_content_record_count, 2);
        drop((first_name, second_name));
    }

    #[test]
    fn rejects_missing_and_size_mismatch() {
        let missing = record(0x21, 0x2000);
        let result = verify_catalog(&[], &[missing]);
        assert_eq!(result.error, CATALOG_CONTENT_NOT_FOUND);
        assert_eq!(result.failing_record_index, 0);

        let expected = record(0x22, 0x2000);
        let (name, entry_value) = entry(expected.content_id, expected.size + 1);
        let result = verify_catalog(&[entry_value], &[expected]);
        assert_eq!(result.error, CATALOG_CONTENT_SIZE_MISMATCH);
        assert_eq!(result.failing_record_index, 0);
        drop(name);
    }

    #[test]
    fn rejects_duplicate_package_names_and_content_ids() {
        let expected = record(0x23, 0x3000);
        let (name_a, entry_a) = entry(expected.content_id, expected.size);
        let (name_b, entry_b) = entry(expected.content_id, expected.size);
        let result = verify_catalog(&[entry_a, entry_b], &[expected]);
        assert_eq!(result.error, CATALOG_DUPLICATE_PACKAGE_ENTRY);
        assert_eq!(result.failing_record_index, 0);

        let result = verify_catalog(&[entry_a], &[expected, expected]);
        assert_eq!(result.error, CATALOG_DUPLICATE_CONTENT_RECORD);
        assert_eq!(result.failing_record_index, 1);
        assert_eq!(result.matched_content_record_count, 1);
        drop((name_a, name_b));
    }

    #[test]
    fn ignores_zero_sized_entries_and_noncanonical_names() {
        let expected = record(0x24, 0x4000);
        let (name, good) = entry(expected.content_id, expected.size);
        let zero = PackageEntryFfi {
            size: 0,
            ..good
        };
        let mut uppercase = name.clone();
        uppercase[..32].make_ascii_uppercase();
        let uppercase_entry = PackageEntryFfi {
            name: uppercase.as_ptr(),
            name_bytes: uppercase.len(),
            size: expected.size,
        };
        let result = verify_catalog(&[zero, uppercase_entry], &[expected]);
        assert_eq!(result.error, CATALOG_CONTENT_NOT_FOUND);
        drop((name, uppercase));
    }

    #[test]
    fn enforces_cnmt_u40_size_and_record_count_limits() {
        let too_large = record(0x25, CATALOG_MAXIMUM_CONTENT_SIZE + 1);
        let result = verify_catalog(&[], &[too_large]);
        assert_eq!(result.error, CATALOG_INVALID_RECORD_SIZE);
        assert_eq!(result.failing_record_index, 0);

        let invalid_count = vec![record(0x26, 0x1000); CATALOG_MAXIMUM_CONTENT_RECORDS + 1];
        let result = verify_catalog(&[], &invalid_count);
        assert_eq!(result.error, CATALOG_INVALID_INPUT);
    }


    #[test]
    fn c_abi_formats_name_and_verifies_borrowed_catalog_inputs() {
        let id = content_id(0x31);
        let mut formatted = [0u8; CATALOG_NCA_NAME_BYTES];
        let format_status = unsafe {
            peanuts_cnmt_make_nca_entry_name(id.as_ptr(), formatted.as_mut_ptr())
        };
        assert_eq!(format_status, CATALOG_OK);

        let expected = record(0x31, 0x8000);
        let (name, descriptor) = entry(expected.content_id, expected.size);
        let mut summary = CatalogResultFfi::default();
        let status = unsafe {
            peanuts_cnmt_verify_package_catalog(
                &descriptor,
                1,
                &expected,
                1,
                &mut summary,
            )
        };
        assert_eq!(status, CATALOG_OK);
        assert_eq!(summary.error, CATALOG_OK);
        assert_eq!(summary.content_record_count, 1);
        assert_eq!(summary.matched_content_record_count, 1);
        assert_eq!(summary.failing_record_index, usize::MAX);
        drop(name);
    }


    #[test]
    fn reconciles_verified_cnmt_and_opens_bounded_nca_entry() {
        let id = content_id(0x51);
        let nca_bytes = b"synthetic-nca-data";
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), nca_bytes)]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = verified_cnmt(vec![record(0x51, nca_bytes.len() as u64)]);

        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.entries()[0].record_index, 0);
        assert_eq!(catalog.entries()[0].content_id, id);
        assert_eq!(catalog.entries()[0].package_entry_index, 0);
        assert_eq!(catalog.entries()[0].size, nca_bytes.len() as u64);

        let view = catalog.open_entry(&package, &id).unwrap();
        let mut output = vec![0u8; nca_bytes.len()];
        view.read_at(0, &mut output).unwrap();
        assert_eq!(output.as_slice(), &nca_bytes[..]);
    }

    #[test]
    fn rejects_missing_and_size_mismatched_verified_content() {
        let other_id = content_id(0x53);
        let other_name = canonical_name(other_id);
        let package_bytes = make_pfs0(&[(other_name.as_str(), b"other-content")]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();

        let missing = verified_cnmt(vec![record(0x52, 13)]);
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &missing),
            Err(CatalogValidationError::ContentNotFound { record_index: 0 })
        );

        let expected = record(0x53, 100);
        let mismatched = verified_cnmt(vec![expected]);
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &mismatched),
            Err(CatalogValidationError::ContentSizeMismatch {
                record_index: 0,
                expected: 100,
                actual: b"other-content".len() as u64,
            })
        );
    }

    #[test]
    fn rejects_duplicate_cnmt_records_and_unverified_metadata() {
        let id = content_id(0x54);
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), b"payload")]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();

        let duplicate_record = record(0x54, b"payload".len() as u64);
        let duplicated = verified_cnmt(vec![duplicate_record, duplicate_record]);
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &duplicated),
            Err(CatalogValidationError::DuplicateContentRecord { record_index: 1 })
        );

        let unverified = VerifiedCnmt::from_parts_for_tests(
            crate::cnmt::CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 0,
                ..crate::cnmt::CnmtSummaryFfi::default()
            },
            vec![record(0x54, b"payload".len() as u64)],
            Vec::new(),
        );
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &unverified),
            Err(CatalogValidationError::UnverifiedCnmt)
        );
    }

    #[test]
    fn detects_cnmt_record_count_mismatch_and_rejects_zero_size() {
        let id = content_id(0x55);
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), b"x")]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();

        let inconsistent = VerifiedCnmt::from_parts_for_tests(
            crate::cnmt::CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..crate::cnmt::CnmtSummaryFfi::default()
            },
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &inconsistent),
            Err(CatalogValidationError::MetadataRecordCountMismatch)
        );

        let zero_size = verified_cnmt(vec![record(0x55, 0)]);
        assert_eq!(
            reconcile_verified_cnmt_with_pfs0(&package, &zero_size),
            Err(CatalogValidationError::InvalidRecordSize { record_index: 0 })
        );
    }

    #[test]
    fn streams_large_nca_entry_and_matches_cnmt_sha256() {
        let id = content_id(0x61);
        let payload: Vec<u8> = (0usize..(1024 * 1024 + 79))
            .map(|index| (index.wrapping_mul(31) & 0xff) as u8)
            .collect();
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), &payload)]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = verified_cnmt(vec![record_with_hash(0x61, &payload)]);
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        let matched = catalog
            .verify_nca_content_hash(&package, &id, 16 * 1024 + 3)
            .unwrap();
        assert_eq!(matched.content_id(), &id);
        assert_eq!(matched.size(), payload.len() as u64);
        assert_eq!(matched.expected_hash(), &sha256::digest(&payload));
        assert!(matched.is_stable());

        let mut first = [0u8; 17];
        matched.read_at(0, &mut first).unwrap();
        assert_eq!(&first, &payload[..17]);

        let mut last = [0u8; 31];
        matched
            .read_at(payload.len() as u64 - last.len() as u64, &mut last)
            .unwrap();
        assert_eq!(&last, &payload[payload.len() - 31..]);
    }

    #[test]
    fn rejects_nca_payload_that_does_not_match_cnmt_hash() {
        let id = content_id(0x62);
        let expected_payload = b"expected valid NCA bytes";
        let actual_payload = b"tampered valid NCA bytes";
        assert_eq!(expected_payload.len(), actual_payload.len());
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), actual_payload)]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = verified_cnmt(vec![record_with_hash(0x62, expected_payload)]);
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        let expected = sha256::digest(expected_payload);
        let actual = sha256::digest(actual_payload);
        assert!(matches!(
            catalog.verify_nca_content_hash(&package, &id, 7),
            Err(NcaContentHashError::HashMismatch {
                expected: found_expected,
                actual: found_actual,
            }) if found_expected == expected && found_actual == actual
        ));
    }

    #[test]
    fn rejects_invalid_stream_chunk_sizes() {
        let id = content_id(0x63);
        let payload = b"non-empty NCA bytes";
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), payload)]);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = verified_cnmt(vec![record_with_hash(0x63, payload)]);
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        assert!(matches!(
            catalog.verify_nca_content_hash(&package, &id, 0),
            Err(NcaContentHashError::InvalidChunkSize)
        ));
        assert!(matches!(
            catalog.verify_nca_content_hash(
                &package,
                &id,
                MAXIMUM_NCA_CONTENT_HASH_CHUNK_BYTES + 1
            ),
            Err(NcaContentHashError::InvalidChunkSize)
        ));
    }

    struct FlippingSource {
        bytes: Vec<u8>,
        stable: std::sync::atomic::AtomicBool,
        flip_on_next_read: std::sync::atomic::AtomicBool,
    }

    impl ReadAt for FlippingSource {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn is_stable(&self) -> bool {
            self.stable.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
            if !self.is_stable() {
                return Err(SourceReadError::SourceChanged);
            }
            let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
            let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
            let source = self.bytes.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
            output.copy_from_slice(source);

            if self.flip_on_next_read.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.stable.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(())
        }
    }

    #[test]
    fn rejects_source_mutation_during_streamed_hashing() {
        use std::sync::atomic::Ordering;

        let id = content_id(0x64);
        let payload = b"stable NCA data until hash read begins";
        let name = canonical_name(id);
        let bytes = make_pfs0(&[(name.as_str(), payload)]);
        let source = FlippingSource {
            bytes,
            stable: std::sync::atomic::AtomicBool::new(true),
            flip_on_next_read: std::sync::atomic::AtomicBool::new(false),
        };
        let package = Pfs0Archive::parse(&source).unwrap();
        let cnmt = verified_cnmt(vec![record_with_hash(0x64, payload)]);
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        source.flip_on_next_read.store(true, Ordering::SeqCst);
        assert!(matches!(
            catalog.verify_nca_content_hash(&package, &id, 8),
            Err(NcaContentHashError::SourceChanged)
        ));
    }

    struct CountingReadAt<'a> {
        bytes: &'a [u8],
        stability_checks: std::cell::Cell<usize>,
        read_calls: std::cell::Cell<usize>,
    }

    impl ReadAt for CountingReadAt<'_> {
        fn len(&self) -> u64 { self.bytes.len() as u64 }

        fn is_stable(&self) -> bool {
            self.stability_checks.set(self.stability_checks.get() + 1);
            true
        }

        fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
            self.read_calls.set(self.read_calls.get() + 1);
            let start = usize::try_from(offset).map_err(|_| SourceReadError::OutOfBounds)?;
            let end = start.checked_add(output.len()).ok_or(SourceReadError::OutOfBounds)?;
            let source = self.bytes.get(start..end).ok_or(SourceReadError::OutOfBounds)?;
            output.copy_from_slice(source);
            Ok(())
        }
    }

    #[test]
    fn default_ufs_chunk_hashes_sequentially_and_avoids_nested_stats() {
        let id = content_id(0x65);
        let payload: Vec<u8> = (0usize..(1024 * 1024 + 79))
            .map(|index| (index.wrapping_mul(17) & 0xff) as u8)
            .collect();
        let name = canonical_name(id);
        let package_bytes = make_pfs0(&[(name.as_str(), &payload)]);
        let source = CountingReadAt {
            bytes: &package_bytes,
            stability_checks: std::cell::Cell::new(0),
            read_calls: std::cell::Cell::new(0),
        };
        let package = Pfs0Archive::parse(&source).unwrap();
        let cnmt = verified_cnmt(vec![record_with_hash(0x65, &payload)]);
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        let entry = package.entry_source(&name).unwrap();
        let erased: &dyn ReadAt = &entry;
        source.stability_checks.set(0);
        source.read_calls.set(0);
        let mut probe = [0u8; 1];
        erased.read_exact_at(0, &mut probe, payload.len() as u64).unwrap();
        assert_eq!(source.stability_checks.get(), 2,
            "PFS0 exact-read forwarding should leave only the backing source's before/after checks");

        source.stability_checks.set(0);
        source.read_calls.set(0);
        let matched = catalog.verify_nca_content_hash_default(&package, &id).unwrap();
        assert_eq!(matched.size(), payload.len() as u64);
        assert_eq!(source.read_calls.get(), 2,
            "the 1 MiB default should split this payload into two sequential reads");
        assert_eq!(source.stability_checks.get(), 7,
            "entry open + entry length + two before/after reads + final validation");
    }

    #[test]
    fn accepts_empty_content_catalog() {
        let result = verify_catalog(&[], &[]);
        assert_eq!(result.error, CATALOG_OK);
        assert_eq!(result.content_record_count, 0);
        assert_eq!(result.matched_content_record_count, 0);
    }
}
