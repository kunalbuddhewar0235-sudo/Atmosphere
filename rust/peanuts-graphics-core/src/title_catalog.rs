//! Switch title ID classification, filename metadata parsing, and
//! base-game/update/DLC grouping for the Peanuts library and `aoc:u`.
//!
//! Nintendo Switch application Title ID layout (verified via Switchbrew):
//! - Base application:   `title_id & 0x1FFF == 0x0000` (e.g. `0x0100DCA0064A6000`)
//! - Update (Patch):     `title_id & 0x1FFF == 0x0800` (e.g. `0x0100DCA0064A6800`)
//! - DLC (AddOnContent): `title_id & 0x1FFF` in `0x1000..=0x1FFF` (index = low 12 bits)

use std::collections::BTreeMap;
use std::sync::Arc;
use crate::memory_pools::{reserve_active_memory_pool, resize_active_memory_pool_lease, MemoryPoolError, MemoryPoolKind, MemoryPoolLease};
use crate::cnmt::CnmtSummaryFfi;
use crate::cnmt_extended_header::{CnmtExtendedMetadataSummaryFfi, OK as CNMT_EXTENDED_METADATA_OK};
use crate::cnmt_title_loader::VerifiedCnmt;

pub const TITLE_ID_OFFSET_MASK: u64 = 0x1FFF;
pub const TITLE_ID_UPDATE_OFFSET: u64 = 0x0800;
pub const TITLE_ID_DLC_BASE_OFFSET: u64 = 0x1000;
pub const MAX_REPORTED_DLC_INDICES: usize = 256;
pub const MAX_VERIFIED_TITLE_PACKAGE_ENTRIES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TitleContentKind {
    BaseGame,
    Update,
    Dlc,
}

/// Classifies a Switch Title ID into base game, update patch, or DLC.
pub const fn classify_title_id(title_id: u64) -> TitleContentKind {
    let offset = title_id & TITLE_ID_OFFSET_MASK;
    if offset == TITLE_ID_UPDATE_OFFSET {
        TitleContentKind::Update
    } else if offset >= TITLE_ID_DLC_BASE_OFFSET {
        TitleContentKind::Dlc
    } else {
        TitleContentKind::BaseGame
    }
}

/// Result of matching a binary CNMT header Title ID to a base application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CnmtTitleIdMatch {
    /// Title ID read from the parsed CNMT header, not from a filename.
    pub cnmt_title_id: u64,
    /// Normalized parent application Title ID.
    pub base_application_id: u64,
    pub kind: TitleContentKind,
    /// Version stored in the CNMT header.
    pub version: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CnmtTitleIdMatchError {
    InvalidCnmtTitleId,
    InvalidExpectedBaseTitleId,
    BaseTitleMismatch,
    ExtendedHeaderNotVerified,
    ContentMetaTypeMismatch,
    ParentApplicationMismatch,
    InvalidPatchId,
}

/// Match a structurally parsed CNMT header against an optional expected base
/// Title ID. This deliberately uses the binary CNMT header fields; filename
/// tags remain display hints only and cannot override the CNMT identity.
pub fn match_cnmt_title_id(
    cnmt: &CnmtSummaryFfi,
    expected_base_title_id: Option<u64>,
) -> Result<CnmtTitleIdMatch, CnmtTitleIdMatchError> {
    let offset = cnmt.title_id & TITLE_ID_OFFSET_MASK;
    let kind = match offset {
        0 => TitleContentKind::BaseGame,
        TITLE_ID_UPDATE_OFFSET => TitleContentKind::Update,
        TITLE_ID_DLC_BASE_OFFSET..=TITLE_ID_OFFSET_MASK => TitleContentKind::Dlc,
        _ => return Err(CnmtTitleIdMatchError::InvalidCnmtTitleId),
    };
    let base_id = base_application_id(cnmt.title_id);
    if let Some(expected) = expected_base_title_id {
        if expected == 0 || expected & TITLE_ID_OFFSET_MASK != 0 {
            return Err(CnmtTitleIdMatchError::InvalidExpectedBaseTitleId);
        }
        if expected != base_id {
            return Err(CnmtTitleIdMatchError::BaseTitleMismatch);
        }
    }
    Ok(CnmtTitleIdMatch {
        cnmt_title_id: cnmt.title_id,
        base_application_id: base_id,
        kind,
        version: cnmt.version,
    })
}

/// Match an authenticated CNMT header together with its verified type-specific
/// extended header. Patch and AddOnContent records must explicitly name the
/// same parent ApplicationId; filenames never participate in this decision.
pub fn match_verified_cnmt_metadata(
    cnmt: &CnmtSummaryFfi,
    extended: &CnmtExtendedMetadataSummaryFfi,
    expected_base_title_id: Option<u64>,
) -> Result<CnmtTitleIdMatch, CnmtTitleIdMatchError> {
    let matched = match_cnmt_title_id(cnmt, expected_base_title_id)?;
    if extended.content_meta_type != cnmt.content_meta_type
        || extended.recognized_type != 1
        || extended.extended_header_validated != 1
        || extended.extended_data_size_validated != 1
        || extended.nested_extended_data_validated != 1
    {
        return Err(CnmtTitleIdMatchError::ExtendedHeaderNotVerified);
    }

    let expected_type = match matched.kind {
        TitleContentKind::BaseGame => 0x80,
        TitleContentKind::Update => 0x81,
        TitleContentKind::Dlc => 0x82,
    };
    if cnmt.content_meta_type != expected_type {
        return Err(CnmtTitleIdMatchError::ContentMetaTypeMismatch);
    }

    match matched.kind {
        TitleContentKind::BaseGame => {
            if extended.patch_id != 0
                && extended.patch_id != matched.base_application_id + TITLE_ID_UPDATE_OFFSET
            {
                return Err(CnmtTitleIdMatchError::InvalidPatchId);
            }
        }
        TitleContentKind::Update | TitleContentKind::Dlc => {
            if extended.application_id != matched.base_application_id {
                return Err(CnmtTitleIdMatchError::ParentApplicationMismatch);
            }
        }
    }
    Ok(matched)
}


/// Returns the parent base Application ID for a base, update, or DLC Title ID.
pub const fn base_application_id(title_id: u64) -> u64 {
    title_id & !TITLE_ID_OFFSET_MASK
}

/// Returns the 1-based/0-based AddOnContent index for a DLC Title ID.
pub const fn dlc_index(title_id: u64) -> Option<u32> {
    let offset = title_id & TITLE_ID_OFFSET_MASK;
    if offset >= TITLE_ID_DLC_BASE_OFFSET {
        Some((offset - TITLE_ID_DLC_BASE_OFFSET) as u32)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTitleFilename {
    pub clean_name: String,
    pub title_id: Option<u64>,
    pub version: Option<u32>,
    pub kind: TitleContentKind,
}

/// Parses optional `[0100XXXXXXXXXXXX]` Title ID and `[vN]` version tags from
/// a package filename without trusting them as cryptographic identity.
pub fn parse_filename_metadata(filename: &str) -> ParsedTitleFilename {
    let stem = filename
        .rsplit_once('.')
        .map(|(head, ext)| {
            if ext.eq_ignore_ascii_case("nsp") || ext.eq_ignore_ascii_case("xci") {
                head
            } else {
                filename
            }
        })
        .unwrap_or(filename);

    let mut title_id = None;
    let mut version = None;
    let mut clean_parts = String::with_capacity(stem.len());
    let mut rest = stem;

    while let Some(open) = rest.find('[') {
        let before = &rest[..open];
        clean_parts.push_str(before);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            clean_parts.push('[');
            clean_parts.push_str(after_open);
            rest = "";
            break;
        };
        let tag = after_open[..close].trim();
        if tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()) && title_id.is_none() {
            title_id = u64::from_str_radix(tag, 16).ok();
        } else if (tag.starts_with('v') || tag.starts_with('V'))
            && tag.len() > 1
            && tag[1..].bytes().all(|b| b.is_ascii_digit())
            && version.is_none()
        {
            version = tag[1..].parse::<u32>().ok();
        } else {
            // Preserve unrecognized bracket tags so distinct titles do not collapse.
            clean_parts.push('[');
            clean_parts.push_str(tag);
            clean_parts.push(']');
        }
        rest = &after_open[close + 1..];
    }
    clean_parts.push_str(rest);

    let clean_name = clean_parts
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let final_name = if clean_name.is_empty() {
        stem.trim().to_string()
    } else {
        clean_name
    };
    let kind = title_id
        .map(classify_title_id)
        .unwrap_or(TitleContentKind::BaseGame);

    ParsedTitleFilename {
        clean_name: final_name,
        title_id,
        version,
        kind,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitlePackageEntry {
    pub uri: String,
    pub filename: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupedBaseTitle {
    pub base_title_id: Option<u64>,
    pub base_entry: Option<TitlePackageEntry>,
    pub display_name: String,
    pub update_entries: Vec<(Option<u32>, TitlePackageEntry)>,
    pub dlc_indices: Vec<u32>,
    pub dlc_entries: Vec<TitlePackageEntry>,
}
/// A package whose identity and version came from a verified binary CNMT,
/// including its validated type-specific extended header. Never construct this
/// from filename tags or folder names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedTitlePackageEntry {
    entry: TitlePackageEntry,
    metadata: CnmtTitleIdMatch,
}

impl VerifiedTitlePackageEntry {
    /// Construct only from CNMT produced by the authenticated metadata-NCA
    /// loader. Public callers cannot forge verified identity from filenames.
    pub fn from_verified_cnmt(
        entry: TitlePackageEntry,
        cnmt: &VerifiedCnmt,
        expected_base_title_id: Option<u64>,
    ) -> Result<Self, CnmtTitleIdMatchError> {
        if cnmt.extended_metadata_status() != CNMT_EXTENDED_METADATA_OK {
            return Err(CnmtTitleIdMatchError::ExtendedHeaderNotVerified);
        }
        let metadata = match_verified_cnmt_metadata(
            cnmt.summary(),
            cnmt.extended_metadata(),
            expected_base_title_id,
        )?;
        Ok(Self { entry, metadata })
    }

    pub fn entry(&self) -> &TitlePackageEntry { &self.entry }
    pub fn metadata(&self) -> CnmtTitleIdMatch { self.metadata }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedGroupedBaseTitle {
    pub base_title_id: u64,
    pub base_entry: Option<TitlePackageEntry>,
    pub update_entries: Vec<(u32, TitlePackageEntry)>,
    /// One entry per DLC index; duplicate package copies do not inflate count.
    pub dlc_entries: Vec<(u32, u32, TitlePackageEntry)>,
    /// Shared System-pool charge for retained package-group metadata.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
}

impl VerifiedGroupedBaseTitle {
    /// Highest verified CNMT update version, if an update package is present.
    pub fn selected_update(&self) -> Option<&(u32, TitlePackageEntry)> {
        self.update_entries.last()
    }

    /// Orphaned update/DLC packages remain visible but cannot launch without a base.
    pub fn is_launchable(&self) -> bool {
        self.base_entry.is_some()
    }

    /// Return the highest verified version for a DLC index.
    pub fn selected_dlc(&self, index: u32) -> Option<&(u32, u32, TitlePackageEntry)> {
        self.dlc_entries.iter().filter(|(dlc_index, _, _)| *dlc_index == index)
            .max_by_key(|(_, version, _)| *version)
    }

    /// Sorted DLC indices, de-duplicated for AOC service reporting.
    pub fn installed_dlc_indices(&self) -> impl Iterator<Item = u32> + '_ {
        self.dlc_entries.iter().map(|(index, _, _)| *index)
    }
}

/// UI-ready library entry. Identity, version, update selection and DLC
/// ownership remain grounded in verified CNMT; NACP contributes display-only
/// title/publisher/version strings and an optional validated icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedTitleLibraryEntry {
    pub title: VerifiedGroupedBaseTitle,
    pub control_metadata: Option<crate::nacp::ExtractedControlLibraryMetadata>,
    /// Shared System-pool charge for the output library index.
    pub _pool_lease: Option<Arc<MemoryPoolLease>>,
}

impl VerifiedTitleLibraryEntry {
    pub fn display_name(&self) -> &str {
        self.control_metadata.as_ref()
            .map(|metadata| metadata.title.as_str())
            .filter(|name| !name.is_empty())
            .or_else(|| self.title.base_entry.as_ref().map(|entry| entry.filename.as_str()))
            .unwrap_or("Unknown title")
    }

    pub fn publisher(&self) -> &str {
        self.control_metadata.as_ref()
            .map(|metadata| metadata.publisher.as_str())
            .unwrap_or("")
    }

    pub fn display_version(&self) -> &str {
        self.control_metadata.as_ref()
            .map(|metadata| metadata.display_version.as_str())
            .unwrap_or("")
    }

    pub fn icon_bytes(&self) -> Option<&[u8]> {
        self.control_metadata.as_ref().map(|metadata| metadata.icon_bytes.as_slice())
    }

    pub fn is_launchable(&self) -> bool {
        self.title.is_launchable()
    }
}

/// Attach authenticated Control-NCA metadata to CNMT-reconciled title groups.
/// Duplicate metadata snapshots for one title are resolved by the highest
/// verified CNMT version; entries without Control metadata remain visible and
/// use their package filename as the display fallback.
pub fn build_verified_title_library(
    groups: Vec<VerifiedGroupedBaseTitle>,
    control_metadata: impl IntoIterator<Item = crate::nacp::ExtractedControlLibraryMetadata>,
) -> Vec<VerifiedTitleLibraryEntry> {
    if groups.is_empty() { return Vec::new(); }
    let output_reserve = match groups.len()
        .checked_mul(core::mem::size_of::<VerifiedTitleLibraryEntry>())
        .and_then(|bytes| u64::try_from(bytes).ok())
    {
        Some(bytes) if bytes > 0 => bytes,
        _ => return Vec::new(),
    };
    // Reserve the output vector and grow the metadata-map allowance before
    // inserting each new title key. This covers temporary BTreeMap nodes and
    // then contracts to the retained output-vector capacity.
    let mut pool_lease = match reserve_active_memory_pool(MemoryPoolKind::System, output_reserve) {
        Ok(lease) => lease,
        Err(_) => return Vec::new(),
    };
    let mut metadata_map_reserve = 0u64;
    let mut by_title_id = BTreeMap::new();
    for metadata in control_metadata {
        let should_replace = by_title_id.get(&metadata.title_id)
            .map(|current: &crate::nacp::ExtractedControlLibraryMetadata| {
                metadata.title_version > current.title_version
            })
            .unwrap_or(true);
        if should_replace {
            if !by_title_id.contains_key(&metadata.title_id) {
                metadata_map_reserve = match metadata_map_reserve.checked_add(
                    (core::mem::size_of::<(u64, crate::nacp::ExtractedControlLibraryMetadata)>() + 96) as u64
                ) {
                    Some(bytes) => bytes,
                    None => return Vec::new(),
                };
                let total_reserve = match output_reserve.checked_add(metadata_map_reserve) {
                    Some(bytes) => bytes,
                    None => return Vec::new(),
                };
                if resize_active_memory_pool_lease(
                    &mut pool_lease,
                    MemoryPoolKind::System,
                    total_reserve,
                ).is_err() {
                    return Vec::new();
                }
            }
            by_title_id.insert(metadata.title_id, metadata);
        }
    }

    let mut output = Vec::new();
    if output.try_reserve_exact(groups.len()).is_err() {
        return Vec::new();
    }
    for title in groups {
        let control_metadata = by_title_id.remove(&title.base_title_id);
        output.push(VerifiedTitleLibraryEntry { title, control_metadata, _pool_lease: None });
    }
    let retained_bytes = output.capacity()
        .checked_mul(core::mem::size_of::<VerifiedTitleLibraryEntry>())
        .and_then(|bytes| u64::try_from(bytes).ok())
        .unwrap_or(u64::MAX);
    if resize_active_memory_pool_lease(
        &mut pool_lease,
        MemoryPoolKind::System,
        retained_bytes,
    ).is_err() {
        return Vec::new();
    }
    let shared_lease = pool_lease.map(Arc::new);
    for entry in &mut output {
        entry._pool_lease = shared_lease.clone();
    }
    output
}

/// Reconcile packages using only identities already authenticated by the
/// verified CNMT matcher. Orphaned updates/DLC remain visible as groups with
/// no base package so callers can report them instead of silently mounting.
pub fn try_group_verified_titles(
    entries: &[VerifiedTitlePackageEntry],
) -> Result<Vec<VerifiedGroupedBaseTitle>, MemoryPoolError> {
    if entries.is_empty() { return Ok(Vec::new()); }
    if entries.len() > MAX_VERIFIED_TITLE_PACKAGE_ENTRIES {
        return Err(MemoryPoolError::InvalidConfiguration);
    }
    let mut precharge_bytes = entries.iter().try_fold(0u64, |total, package| {
        let entry = &package.entry;
        let estimate = core::mem::size_of::<VerifiedGroupedBaseTitle>()
            .checked_add(core::mem::size_of::<TitlePackageEntry>() + 128)
            .and_then(|bytes| bytes.checked_add(entry.uri.capacity()))
            .and_then(|bytes| bytes.checked_add(entry.filename.capacity()))
            .and_then(|bytes| u64::try_from(bytes).ok())?;
        total.checked_add(estimate)
    }).ok_or(MemoryPoolError::CounterOverflow)?;
    precharge_bytes = precharge_bytes.max(1);
    let mut pool_lease = reserve_active_memory_pool(MemoryPoolKind::System, precharge_bytes)?;
    let mut groups: BTreeMap<u64, VerifiedGroupedBaseTitle> = BTreeMap::new();
    for package in entries {
        let metadata = package.metadata;
        let group = groups.entry(metadata.base_application_id).or_insert_with(|| {
            VerifiedGroupedBaseTitle {
                base_title_id: metadata.base_application_id,
                base_entry: None,
                update_entries: Vec::new(),
                dlc_entries: Vec::new(),
                _pool_lease: None,
            }
        });
        match metadata.kind {
            TitleContentKind::BaseGame => {
                if group.base_entry.is_none() {
                    group.base_entry = Some(package.entry.clone());
                }
            }
            TitleContentKind::Update => {
                if !group.update_entries.iter().any(|(version, _)| *version == metadata.version) {
                    group.update_entries.push((metadata.version, package.entry.clone()));
                }
            }
            TitleContentKind::Dlc => {
                let Some(index) = dlc_index(metadata.cnmt_title_id) else { continue };
                if let Some(existing) = group.dlc_entries.iter_mut().find(|(old_index, _, _)| *old_index == index) {
                    if metadata.version > existing.1 {
                        *existing = (index, metadata.version, package.entry.clone());
                    }
                } else {
                    group.dlc_entries.push((index, metadata.version, package.entry.clone()));
                }
            }
        }
    }
    for group in groups.values_mut() {
        group.update_entries.sort_by_key(|(version, _)| *version);
        group.dlc_entries.sort_by_key(|(index, _, _)| *index);
    }
    let mut output: Vec<VerifiedGroupedBaseTitle> = groups.into_values().collect();
    let retained_bytes = output.capacity()
        .checked_mul(core::mem::size_of::<VerifiedGroupedBaseTitle>())
        .and_then(|bytes| output.iter().try_fold(bytes, |total, group| {
            let mut next = total
                .checked_add(group.update_entries.capacity().checked_mul(core::mem::size_of::<(u32, TitlePackageEntry)>())?)?
                .checked_add(group.dlc_entries.capacity().checked_mul(core::mem::size_of::<(u32, u32, TitlePackageEntry)>())?)?;
            let mut add_entry = |entry: &TitlePackageEntry| {
                next = next.checked_add(entry.uri.capacity())?.checked_add(entry.filename.capacity())?;
                Some(())
            };
            if let Some(entry) = group.base_entry.as_ref() { add_entry(entry)?; }
            for (_, entry) in &group.update_entries { add_entry(entry)?; }
            for (_, _, entry) in &group.dlc_entries { add_entry(entry)?; }
            Some(next)
        }))
        .and_then(|bytes| u64::try_from(bytes).ok())
        .ok_or(MemoryPoolError::CounterOverflow)?;
    if retained_bytes == 0 {
        pool_lease.take();
    } else if let Some(lease) = pool_lease.as_mut() {
        lease.resize(retained_bytes)?;
    }
    let shared_lease = pool_lease.map(Arc::new);
    for group in &mut output { group._pool_lease = shared_lease.clone(); }
    Ok(output)
}

/// Compatibility wrapper: on a real pool limit failure, return no partially
/// grouped library; callers may use try_group_verified_titles for diagnostics.
pub fn group_verified_titles(
    entries: &[VerifiedTitlePackageEntry],
) -> Vec<VerifiedGroupedBaseTitle> {
    try_group_verified_titles(entries).unwrap_or_default()
}

/// Groups base games, updates, and DLC packages by base Application ID.
/// Packages without a recognizable Title ID remain standalone base entries.
pub fn group_titles(entries: &[TitlePackageEntry]) -> Vec<GroupedBaseTitle> {
    let mut keyed: BTreeMap<u64, GroupedBaseTitle> = BTreeMap::new();
    let mut unkeyed: Vec<GroupedBaseTitle> = Vec::new();

    for entry in entries {
        let parsed = parse_filename_metadata(&entry.filename);
        let Some(tid) = parsed.title_id else {
            unkeyed.push(GroupedBaseTitle {
                base_title_id: None,
                base_entry: Some(entry.clone()),
                display_name: parsed.clean_name,
                update_entries: Vec::new(),
                dlc_indices: Vec::new(),
                dlc_entries: Vec::new(),
            });
            continue;
        };
        let base_id = base_application_id(tid);
        let group = keyed.entry(base_id).or_insert_with(|| GroupedBaseTitle {
            base_title_id: Some(base_id),
            base_entry: None,
            display_name: parsed.clean_name.clone(),
            update_entries: Vec::new(),
            dlc_indices: Vec::new(),
            dlc_entries: Vec::new(),
        });

        match parsed.kind {
            TitleContentKind::BaseGame => {
                if group.base_entry.is_none() {
                    group.base_entry = Some(entry.clone());
                    group.display_name = parsed.clean_name;
                }
            }
            TitleContentKind::Update => {
                group.update_entries.push((parsed.version, entry.clone()));
            }
            TitleContentKind::Dlc => {
                if let Some(idx) = dlc_index(tid) {
                    if !group.dlc_indices.contains(&idx)
                        && group.dlc_indices.len() < MAX_REPORTED_DLC_INDICES
                    {
                        group.dlc_indices.push(idx);
                    }
                }
                group.dlc_entries.push(entry.clone());
            }
        }
    }

    let mut out = Vec::with_capacity(keyed.len() + unkeyed.len());
    for (_, mut group) in keyed {
        group.update_entries.sort_by_key(|(v, _)| v.unwrap_or(0));
        group.dlc_indices.sort_unstable();
        group.dlc_indices.dedup();
        out.push(group);
    }
    out.extend(unkeyed);
    out
}

pub fn abi_self_check() -> bool {
    matches!(classify_title_id(0x0100_DCA0_064A_6000), TitleContentKind::BaseGame)
        && matches!(classify_title_id(0x0100_DCA0_064A_6800), TitleContentKind::Update)
        && matches!(classify_title_id(0x0100_DCA0_064A_7001), TitleContentKind::Dlc)
        && base_application_id(0x0100_DCA0_064A_6800) == 0x0100_DCA0_064A_6000
        && base_application_id(0x0100_DCA0_064A_7001) == 0x0100_DCA0_064A_6000
        && matches!(dlc_index(0x0100_DCA0_064A_7001), Some(1))
        && match_verified_cnmt_metadata(
            &CnmtSummaryFfi { title_id: 0x0100_DCA0_064A_6800, content_meta_type: 0x81, ..Default::default() },
            &CnmtExtendedMetadataSummaryFfi { content_meta_type: 0x81, recognized_type: 1, extended_header_validated: 1, extended_data_size_validated: 1, nested_extended_data_validated: 1, application_id: 0x0100_DCA0_064A_6000, ..Default::default() },
            Some(0x0100_DCA0_064A_6000),
        ).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verified_package(title_id: u64, kind: TitleContentKind, version: u32, name: &str) -> VerifiedTitlePackageEntry {
        VerifiedTitlePackageEntry {
            entry: TitlePackageEntry { uri: format!("content://{name}"), filename: name.to_owned(), size_bytes: 1 },
            metadata: CnmtTitleIdMatch { cnmt_title_id: title_id, base_application_id: base_application_id(title_id), kind, version },
        }
    }

    #[test]
    fn verified_catalog_uses_cnmt_versions_and_deduplicates_dlc_indices() {
        let base = 0x0100_DCA0_064A_6000;
        let entries = vec![
            verified_package(base | 0x1001, TitleContentKind::Dlc, 0, "dlc-one.nsp"),
            verified_package(base | TITLE_ID_UPDATE_OFFSET, TitleContentKind::Update, 196608, "update-old.nsp"),
            verified_package(base, TitleContentKind::BaseGame, 0, "base.nsp"),
            verified_package(base | TITLE_ID_UPDATE_OFFSET, TitleContentKind::Update, 262144, "update-new.nsp"),
            verified_package(base | 0x1001, TitleContentKind::Dlc, 1, "dlc-one-new.nsp"),
            verified_package(base | 0x1002, TitleContentKind::Dlc, 0, "dlc-two.nsp"),
        ];
        let groups = group_verified_titles(&entries);
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group.base_entry.as_ref().unwrap().filename, "base.nsp");
        assert_eq!(group.update_entries.len(), 2);
        assert_eq!(group.selected_update().unwrap().0, 262144);
        assert_eq!(group.selected_update().unwrap().1.filename, "update-new.nsp");
        assert_eq!(group.dlc_entries.len(), 2);
        assert_eq!(group.dlc_entries[0].0, 1);
        assert_eq!(group.dlc_entries[0].2.filename, "dlc-one-new.nsp");
        assert_eq!(group.dlc_entries[1].0, 2);
    }

    #[test]
    fn verified_group_exposes_launchability_and_highest_dlc_version() {
        let base = 0x0100_DCA0_064A_6000;
        let entries = vec![
            verified_package(base | 0x1002, TitleContentKind::Dlc, 1, "dlc-two-old.nsp"),
            verified_package(base | 0x1002, TitleContentKind::Dlc, 4, "dlc-two-new.nsp"),
            verified_package(base, TitleContentKind::BaseGame, 0, "base.nsp"),
        ];
        let groups = group_verified_titles(&entries);
        let group = &groups[0];
        assert!(group.is_launchable());
        assert_eq!(group.selected_dlc(2).map(|(_, version, entry)| (*version, entry.filename.as_str())),
            Some((4, "dlc-two-new.nsp")));
        assert_eq!(group.installed_dlc_indices().collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn verified_catalog_preserves_orphaned_updates_for_diagnostics() {
        let base = 0x0100_DCA0_064A_6000;
        let entries = vec![verified_package(base | TITLE_ID_UPDATE_OFFSET, TitleContentKind::Update, 1, "orphan-update.nsp")];
        let groups = group_verified_titles(&entries);
        assert_eq!(groups.len(), 1);
        assert!(groups[0].base_entry.is_none());
        assert_eq!(groups[0].selected_update().unwrap().1.filename, "orphan-update.nsp");
    }
    #[test]
    fn library_metadata_is_attached_to_verified_base_identity_and_uses_highest_version() {
        let base = 0x0100_DCA0_064A_6000;
        let groups = group_verified_titles(&[
            verified_package(base, TitleContentKind::BaseGame, 0, "base-game.nsp"),
            verified_package(base | TITLE_ID_UPDATE_OFFSET, TitleContentKind::Update, 196608, "update.nsp"),
            verified_package(base | 0x1001, TitleContentKind::Dlc, 0, "dlc.nsp"),
        ]);
        let stale = crate::nacp::ExtractedControlLibraryMetadata {
            title_id: base,
            title_version: 0,
            title: "Old title".to_owned(),
            publisher: "Publisher".to_owned(),
            display_version: "1.0".to_owned(),
            language: crate::nacp::NacpLanguage::AmericanEnglish,
            icon_bytes: Arc::new(vec![0x89, b'P', b'N', b'G']),
            _icon_pool_lease: None,
            _metadata_pool_lease: None,
        };
        let current = crate::nacp::ExtractedControlLibraryMetadata {
            title_id: base,
            title_version: 1,
            title: "Display title".to_owned(),
            publisher: "Studio".to_owned(),
            display_version: "1.1".to_owned(),
            language: crate::nacp::NacpLanguage::AmericanEnglish,
            icon_bytes: Arc::new(vec![0x89, b'P', b'N', b'G', 1]),
            _icon_pool_lease: None,
            _metadata_pool_lease: None,
        };
        let library = build_verified_title_library(groups, [stale, current]);
        assert_eq!(library.len(), 1);
        assert_eq!(library[0].display_name(), "Display title");
        assert_eq!(library[0].publisher(), "Studio");
        assert_eq!(library[0].display_version(), "1.1");
        assert_eq!(library[0].icon_bytes(), Some(&[0x89, b'P', b'N', b'G', 1][..]));
        assert!(library[0].is_launchable());
        assert_eq!(library[0].title.installed_dlc_indices().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn library_entries_keep_filename_fallback_when_control_metadata_is_missing() {
        let base = 0x0100_DCA0_064A_6000;
        let groups = group_verified_titles(&[
            verified_package(base, TitleContentKind::BaseGame, 0, "fallback-game.nsp"),
        ]);
        let library = build_verified_title_library(groups, []);
        assert_eq!(library[0].display_name(), "fallback-game.nsp");
        assert_eq!(library[0].publisher(), "");
        assert_eq!(library[0].icon_bytes(), None);
    }

    #[test]
    fn classifies_base_update_and_dlc_title_ids() {
        // Luigi's Mansion 3 family
        assert_eq!(classify_title_id(0x0100_DCA0_064A_6000), TitleContentKind::BaseGame);
        assert_eq!(classify_title_id(0x0100_DCA0_064A_6800), TitleContentKind::Update);
        assert_eq!(classify_title_id(0x0100_DCA0_064A_7001), TitleContentKind::Dlc);
        assert_eq!(base_application_id(0x0100_DCA0_064A_6800), 0x0100_DCA0_064A_6000);
        assert_eq!(base_application_id(0x0100_DCA0_064A_7001), 0x0100_DCA0_064A_6000);
        assert_eq!(dlc_index(0x0100_DCA0_064A_7001), Some(1));
        assert_eq!(dlc_index(0x0100_DCA0_064A_6000), None);

        // Breath of the Wild family
        assert_eq!(classify_title_id(0x0100_7EF0_0011_E000), TitleContentKind::BaseGame);
        assert_eq!(classify_title_id(0x0100_7EF0_0011_E800), TitleContentKind::Update);
        assert_eq!(classify_title_id(0x0100_7EF0_0011_F002), TitleContentKind::Dlc);
        assert_eq!(base_application_id(0x0100_7EF0_0011_F002), 0x0100_7EF0_0011_E000);
        assert_eq!(dlc_index(0x0100_7EF0_0011_F002), Some(2));
    }

    #[test]
    fn matches_binary_cnmt_title_ids_for_base_update_and_dlc() {
        let base = 0x0100_DCA0_064A_6000;
        let cases = [
            (base, TitleContentKind::BaseGame),
            (base | TITLE_ID_UPDATE_OFFSET, TitleContentKind::Update),
            (base | 0x1001, TitleContentKind::Dlc),
        ];
        for (title_id, expected_kind) in cases {
            let summary = CnmtSummaryFfi { title_id, version: 196608, ..Default::default() };
            let matched = match_cnmt_title_id(&summary, Some(base)).unwrap();
            assert_eq!(matched.cnmt_title_id, title_id);
            assert_eq!(matched.base_application_id, base);
            assert_eq!(matched.kind, expected_kind);
            assert_eq!(matched.version, 196608);
        }
    }

    #[test]
    fn rejects_binary_cnmt_title_id_mismatch_and_invalid_offsets() {
        let base = 0x0100_DCA0_064A_6000;
        let wrong_base = CnmtSummaryFfi { title_id: 0x0100_7EF0_0011_E000, ..Default::default() };
        assert_eq!(match_cnmt_title_id(&wrong_base, Some(base)), Err(CnmtTitleIdMatchError::BaseTitleMismatch));
        let invalid_offset = CnmtSummaryFfi { title_id: base | 0x0900, ..Default::default() };
        assert_eq!(match_cnmt_title_id(&invalid_offset, None), Err(CnmtTitleIdMatchError::InvalidCnmtTitleId));
        let update = CnmtSummaryFfi { title_id: base | TITLE_ID_UPDATE_OFFSET, ..Default::default() };
        assert_eq!(match_cnmt_title_id(&update, Some(base | TITLE_ID_UPDATE_OFFSET)), Err(CnmtTitleIdMatchError::InvalidExpectedBaseTitleId));
    }

    #[test]
    fn verified_extended_headers_bind_patch_and_dlc_to_the_exact_application() {
        let base = 0x0100_DCA0_064A_6000;
        let mut base_cnmt = CnmtSummaryFfi {
            title_id: base,
            content_meta_type: 0x80,
            version: 0,
            ..Default::default()
        };
        let mut base_ext = CnmtExtendedMetadataSummaryFfi {
            content_meta_type: 0x80,
            recognized_type: 1,
            extended_header_validated: 1,
            extended_data_size_validated: 1,
            nested_extended_data_validated: 1,
            patch_id: base + TITLE_ID_UPDATE_OFFSET,
            ..Default::default()
        };
        let matched = match_verified_cnmt_metadata(&base_cnmt, &base_ext, Some(base)).unwrap();
        assert_eq!(matched.kind, TitleContentKind::BaseGame);
        assert_eq!(matched.base_application_id, base);

        let update_cnmt = CnmtSummaryFfi {
            title_id: base + TITLE_ID_UPDATE_OFFSET,
            content_meta_type: 0x81,
            version: 196608,
            ..Default::default()
        };
        let update_ext = CnmtExtendedMetadataSummaryFfi {
            content_meta_type: 0x81,
            recognized_type: 1,
            extended_header_validated: 1,
            extended_data_size_validated: 1,
            nested_extended_data_validated: 1,
            application_id: base,
            ..Default::default()
        };
        let update = match_verified_cnmt_metadata(&update_cnmt, &update_ext, Some(base)).unwrap();
        assert_eq!(update.kind, TitleContentKind::Update);
        assert_eq!(update.version, 196608);

        let dlc_cnmt = CnmtSummaryFfi {
            title_id: base + 0x1002,
            content_meta_type: 0x82,
            version: 0,
            ..Default::default()
        };
        let dlc_ext = CnmtExtendedMetadataSummaryFfi {
            content_meta_type: 0x82,
            recognized_type: 1,
            extended_header_validated: 1,
            extended_data_size_validated: 1,
            nested_extended_data_validated: 1,
            application_id: base,
            ..Default::default()
        };
        let dlc = match_verified_cnmt_metadata(&dlc_cnmt, &dlc_ext, Some(base)).unwrap();
        assert_eq!(dlc.kind, TitleContentKind::Dlc);
        assert_eq!(dlc_index(dlc.cnmt_title_id), Some(2));

        base_cnmt.content_meta_type = 0x81;
        assert_eq!(
            match_verified_cnmt_metadata(&base_cnmt, &base_ext, Some(base)),
            Err(CnmtTitleIdMatchError::ExtendedHeaderNotVerified)
        );
        base_ext.patch_id = base + 0x1000;
        assert_eq!(
            match_verified_cnmt_metadata(
                &CnmtSummaryFfi { title_id: base, content_meta_type: 0x80, ..Default::default() },
                &base_ext,
                Some(base),
            ),
            Err(CnmtTitleIdMatchError::InvalidPatchId)
        );
    }

    #[test]
    fn verified_patch_and_dlc_parent_ids_must_match_exactly() {
        let base = 0x0100_DCA0_064A_6000;
        let update = CnmtSummaryFfi {
            title_id: base + TITLE_ID_UPDATE_OFFSET,
            content_meta_type: 0x81,
            ..Default::default()
        };
        let wrong_parent = CnmtExtendedMetadataSummaryFfi {
            content_meta_type: 0x81,
            recognized_type: 1,
            extended_header_validated: 1,
            extended_data_size_validated: 1,
            nested_extended_data_validated: 1,
            application_id: base + 0x2000,
            ..Default::default()
        };
        assert_eq!(
            match_verified_cnmt_metadata(&update, &wrong_parent, Some(base)),
            Err(CnmtTitleIdMatchError::ParentApplicationMismatch)
        );
        let unverified = CnmtExtendedMetadataSummaryFfi {
            content_meta_type: 0x81,
            recognized_type: 1,
            application_id: base,
            ..Default::default()
        };
        assert_eq!(
            match_verified_cnmt_metadata(&update, &unverified, Some(base)),
            Err(CnmtTitleIdMatchError::ExtendedHeaderNotVerified)
        );
    }

    #[test]
    fn parses_filename_tags_and_groups_updates_and_dlc() {
        let entries = vec![
            TitlePackageEntry {
                uri: "u:upd".into(),
                filename: "Luigi's Mansion 3 [0100DCA0064A6800][v196608].nsp".into(),
                size_bytes: 500,
            },
            TitlePackageEntry {
                uri: "u:base".into(),
                filename: "Luigi's Mansion 3 [0100DCA0064A6000][v0].nsp".into(),
                size_bytes: 6000,
            },
            TitlePackageEntry {
                uri: "u:dlc2".into(),
                filename: "Luigi's Mansion 3 DLC 2 [0100DCA0064A7002][v0].nsp".into(),
                size_bytes: 200,
            },
            TitlePackageEntry {
                uri: "u:dlc1".into(),
                filename: "Luigi's Mansion 3 DLC 1 [0100DCA0064A7001][v0].nsp".into(),
                size_bytes: 100,
            },
        ];
        let grouped = group_titles(&entries);
        assert_eq!(grouped.len(), 1);
        let g = &grouped[0];
        assert_eq!(g.base_title_id, Some(0x0100_DCA0_064A_6000));
        assert_eq!(g.display_name, "Luigi's Mansion 3");
        assert_eq!(g.base_entry.as_ref().unwrap().uri, "u:base");
        assert_eq!(g.update_entries.len(), 1);
        assert_eq!(g.update_entries[0].0, Some(196608));
        assert_eq!(g.dlc_indices, vec![1, 2]);
        assert_eq!(g.dlc_entries.len(), 2);
    }
}
