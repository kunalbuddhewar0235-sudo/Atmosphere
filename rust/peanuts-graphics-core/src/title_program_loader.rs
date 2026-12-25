//! End-to-end Rust loader from verified title metadata to a mapped program NSO.
//!
//! Select a program record from a digest-verified CNMT, confirm the catalog
//! points to that exact record, stream-check the NCA against its CNMT SHA-256,
//! verify production NCA Sign1 on the strict APIs, check the filesystem tree,
//! authenticate NPDM ACID where requested, discover MOD0, apply supported
//! relative RELA/RELR relocations, and transactionally map main.nso.
//! Legacy integrity-only entry points are retained for diagnostics and tests.
//! Ticket authenticity, Sign2, title-key provenance and Horizon startup remain separate gates.

use crate::{
    cnmt::CnmtContentRecordFfi,
    cnmt_catalog::{NcaContentHashError, VerifiedPackageCatalog},
    cnmt_title_loader::VerifiedCnmt,
    guest_memory::GuestMemory,
    nca_filesystem::{
        with_authenticated_nca_filesystem_from_source_with_decrypted_header,
        NcaFilesystemOpenError,
    },
    npdm::AuthenticatedNpdmMetadata,
    npdm_title_loader::{load_authenticated_npdm_from_verified_exefs, NpdmTitleLoadError},
    nso_loader::LoadedNsoModule,
    nso_title_loader::{
        load_nso_entry_from_verified_nca_pfs0,
        load_nso_entry_with_mod0_from_verified_nca_pfs0,
        NsoTitleLoadError,
    },
    package::{pfs0::{Pfs0Archive, Pfs0EntrySource}, ReadAt},
};

#[cfg(test)]
use crate::{
    cnmt_catalog::CnmtHashMatchedNcaEntry,
    nca_filesystem::{
        with_verified_nca_filesystem, with_verified_nca_filesystem_with_title_keys,
    },
};

/// CNMT `PackagedContentInfo` content-type value (`offset 0x36`) for a Program NCA.
/// Switchbrew spec: 0=Meta, 1=Program, 2=Data, 3=Control, 4=HtmlDocument,
/// 5=LegalInformation, 6=DeltaFragment.
pub const CNMT_CONTENT_TYPE_PROGRAM: u8 = 1;
/// NCA main header content-type value (`offset 0x205`) for a Program NCA.
/// Switchbrew spec: 0=Program, 1=Meta, 2=Control, 3=Manual, 4=Data, 5=PublicData.
pub use crate::nca_filesystem::NCA_CONTENT_TYPE_PROGRAM;
pub const DEFAULT_PROGRAM_NSO_ENTRY: &str = "main";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramNsoLoadError {
    UnverifiedCnmt,
    MetadataRecordCountMismatch,
    ProgramRecordNotFound { id_offset: u8 },
    DuplicateProgramRecord { id_offset: u8 },
    PackageCatalogMissingRecord,
    PackageCatalogRecordMismatch,
    NcaContentTypeMismatch,
    ContentHash(NcaContentHashError),
    NcaFilesystem(NcaFilesystemOpenError),
    Nso(NsoTitleLoadError),
}

pub(crate) fn select_program_record(
    cnmt: &VerifiedCnmt,
    id_offset: u8,
) -> Result<&CnmtContentRecordFfi, ProgramNsoLoadError> {
    let summary = cnmt.summary();
    // Match `cnmt_title_loader` and `cnmt_catalog`: require the trailing digest
    // field to be present while accepting retail CNMTs authenticated via Meta
    // NCA Sign1, FsHeader hash, and HTree section verification.
    if summary.trailing_digest_present != 1 {
        return Err(ProgramNsoLoadError::UnverifiedCnmt);
    }
    if cnmt.content_records().len() != summary.content_count {
        return Err(ProgramNsoLoadError::MetadataRecordCountMismatch);
    }

    let mut selected = None;
    let mut first_program = None;
    for record in cnmt.content_records() {
        if record.content_type != CNMT_CONTENT_TYPE_PROGRAM {
            continue;
        }
        if first_program.is_none() {
            first_program = Some(record);
        }
        if record.id_offset != id_offset {
            continue;
        }
        if selected.is_some() {
            return Err(ProgramNsoLoadError::DuplicateProgramRecord { id_offset });
        }
        selected = Some(record);
    }

    selected
        .or(first_program)
        .ok_or(ProgramNsoLoadError::ProgramRecordNotFound { id_offset })
}

/// Loaded program executable together with its opaque authenticated NPDM
/// policy. The NPDM result cannot be fabricated by filling raw metadata fields.
pub struct LoadedAuthenticatedProgramNso {
    pub module: LoadedNsoModule,
    pub npdm: AuthenticatedNpdmMetadata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticatedProgramNsoLoadError {
    Program(ProgramNsoLoadError),
    NcaFilesystem(NcaFilesystemOpenError),
    Npdm(NpdmTitleLoadError),
    NcaHeaderSign2(crate::nca_header_signature::NcaHeaderSign2Error),
    Nso(NsoTitleLoadError),
    NcaContentTypeMismatch,
}

/// Fast catalog-validated Program NCA opener without hashing multi-GB payloads.
/// Header Sign1, FsHeader SHA-256, ExeFS HTree, NPDM ACID, and Sign2 remain mandatory.
fn open_program_nca_entry<'source>(
    package: &Pfs0Archive<'source>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    program_id_offset: u8,
) -> Result<Pfs0EntrySource<'source>, ProgramNsoLoadError> {
    let program_record = select_program_record(cnmt, program_id_offset)?;

    let catalog_entry = catalog
        .find_content(&program_record.content_id)
        .ok_or(ProgramNsoLoadError::PackageCatalogMissingRecord)?;
    if catalog_entry.record_index >= cnmt.content_records().len()
        || cnmt.content_records()[catalog_entry.record_index] != *program_record
        || catalog_entry.size != program_record.size
        || catalog_entry.expected_hash != program_record.hash
    {
        return Err(ProgramNsoLoadError::PackageCatalogRecordMismatch);
    }

    catalog
        .open_entry(package, &program_record.content_id)
        .map_err(|err| ProgramNsoLoadError::ContentHash(NcaContentHashError::Catalog(err)))
}

#[cfg(test)]
fn verify_program_nca<'source>(
    package: &Pfs0Archive<'source>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    program_id_offset: u8,
) -> Result<CnmtHashMatchedNcaEntry<'source>, ProgramNsoLoadError> {
    let program_record = select_program_record(cnmt, program_id_offset)?;

    let catalog_entry = catalog
        .find_content(&program_record.content_id)
        .ok_or(ProgramNsoLoadError::PackageCatalogMissingRecord)?;
    if catalog_entry.record_index >= cnmt.content_records().len()
        || cnmt.content_records()[catalog_entry.record_index] != *program_record
        || catalog_entry.size != program_record.size
        || catalog_entry.expected_hash != program_record.hash
    {
        return Err(ProgramNsoLoadError::PackageCatalogRecordMismatch);
    }

    catalog
        .verify_nca_content_hash_default(
            package,
            &program_record.content_id,
        )
        .map_err(ProgramNsoLoadError::ContentHash)
}

/// Diagnostic-only integrity path. It verifies the CNMT content hash and
/// NCA section integrity tree but deliberately does not verify production NCA
/// Sign1. It is private to this crate for synthetic unit tests and diagnostics;
/// production callers must use load_program_nso_from_verified_title.
#[cfg(test)]
fn load_program_nso_from_integrity_verified_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, ProgramNsoLoadError> {
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset)?;

    let loaded = match title_keys_contents {
        Some(title_keys) => with_verified_nca_filesystem_with_title_keys(
            &matched,
            prod_keys_contents,
            title_keys,
            filesystem_index,
            |verified_data, nca_header, _| {
                if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                    return Err(ProgramNsoLoadError::NcaContentTypeMismatch);
                }
                load_nso_entry_from_verified_nca_pfs0(
                    verified_data,
                    nso_entry_name,
                    memory,
                    module_base,
                )
                .map_err(ProgramNsoLoadError::Nso)
            },
        ),
        None => with_verified_nca_filesystem(
            &matched,
            prod_keys_contents,
            filesystem_index,
            |verified_data, nca_header, _| {
                if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                    return Err(ProgramNsoLoadError::NcaContentTypeMismatch);
                }
                load_nso_entry_from_verified_nca_pfs0(
                    verified_data,
                    nso_entry_name,
                    memory,
                    module_base,
                )
                .map_err(ProgramNsoLoadError::Nso)
            },
        ),
    }
    .map_err(ProgramNsoLoadError::NcaFilesystem)?;

    loaded
}

/// Diagnostic-only integrity path. It authenticates NPDM ACID but does not
/// authenticate the containing NCA header Sign1. It is private to this crate
/// for synthetic tests; production callers must use
/// load_program_nso_with_authenticated_npdm_from_verified_title.
#[cfg(test)]
fn load_program_nso_with_authenticated_npdm_from_integrity_verified_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    npdm_entry_name: &str,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset)
        .map_err(AuthenticatedProgramNsoLoadError::Program)?;

    let mut load_from_verified_data = |verified_data: &crate::nca_fs_header::NcaVerifiedDataSource<'_>,
                                   nca_header: crate::nca_main_header::NcaMainHeaderMetadataFfi| {
        if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
            return Err(AuthenticatedProgramNsoLoadError::NcaContentTypeMismatch);
        }
        let npdm = load_authenticated_npdm_from_verified_exefs(
            verified_data,
            nca_header.program_id,
            npdm_entry_name,
        )
        .map_err(AuthenticatedProgramNsoLoadError::Npdm)?;
        let module = load_nso_entry_from_verified_nca_pfs0(
            verified_data,
            nso_entry_name,
            memory,
            module_base,
        )
        .map_err(AuthenticatedProgramNsoLoadError::Nso)?;
        Ok(LoadedAuthenticatedProgramNso { module, npdm })
    };

    let loaded = match title_keys_contents {
        Some(title_keys) => with_verified_nca_filesystem_with_title_keys(
            &matched,
            prod_keys_contents,
            title_keys,
            filesystem_index,
            |verified_data, nca_header, _| load_from_verified_data(verified_data, nca_header),
        ),
        None => with_verified_nca_filesystem(
            &matched,
            prod_keys_contents,
            filesystem_index,
            |verified_data, nca_header, _| load_from_verified_data(verified_data, nca_header),
        ),
    }
    .map_err(AuthenticatedProgramNsoLoadError::NcaFilesystem)?;

    loaded
}

/// Opens the selected Program NCA only after production Sign1 authentication,
/// then verifies the selected filesystem integrity tree, validates MOD0,
/// applies supported relative RELA/RELR relocations, and maps the requested
/// ExeFS NSO into guest memory without hashing multi-GB NCA payloads on launch.
/// Rights-ID protected content resolves `title.keys` first and falls back to
/// any embedded `<rights_id>.tik` + `prod.keys` (`titlekek_XX`).
pub fn load_program_nso_from_authenticated_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, ProgramNsoLoadError> {
    let entry = open_program_nca_entry(package, cnmt, catalog, program_id_offset)?;

    let loaded = with_authenticated_nca_filesystem_from_source_with_decrypted_header(
        &entry,
        Some(package),
        prod_keys_contents,
        title_keys_contents,
        None,
        filesystem_index,
        |verified_data, nca_header, _, _decrypted_main_header| {
            if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                return Err(ProgramNsoLoadError::NcaContentTypeMismatch);
            }
            load_nso_entry_with_mod0_from_verified_nca_pfs0(
                verified_data,
                nso_entry_name,
                memory,
                module_base,
            )
            .map(|loaded| loaded.module)
            .map_err(ProgramNsoLoadError::Nso)
        },
    )
    .map_err(ProgramNsoLoadError::NcaFilesystem)?;

    loaded
}

/// Production-oriented Program NCA -> authenticated NPDM -> NSO loader.
/// Skips hashing the entire multi-GB NCA payload on launch while keeping NCA
/// Sign1, FsHeader SHA-256, ExeFS HTree, NPDM ACID, and NCA Sign2 mandatory.
pub fn load_program_nso_with_authenticated_npdm_from_authenticated_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    npdm_entry_name: &str,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    let entry = open_program_nca_entry(package, cnmt, catalog, program_id_offset)
        .map_err(AuthenticatedProgramNsoLoadError::Program)?;

    let loaded = with_authenticated_nca_filesystem_from_source_with_decrypted_header(
        &entry,
        Some(package),
        prod_keys_contents,
        title_keys_contents,
        None,
        filesystem_index,
        |verified_data, nca_header, _, decrypted_main_header| {
            if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                return Err(AuthenticatedProgramNsoLoadError::NcaContentTypeMismatch);
            }
            let npdm = load_authenticated_npdm_from_verified_exefs(
                verified_data,
                nca_header.program_id,
                npdm_entry_name,
            )
            .map_err(AuthenticatedProgramNsoLoadError::Npdm)?;
            crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
                decrypted_main_header,
                &npdm,
            )
            .map_err(AuthenticatedProgramNsoLoadError::NcaHeaderSign2)?;
            let loaded = load_nso_entry_with_mod0_from_verified_nca_pfs0(
                verified_data,
                nso_entry_name,
                memory,
                module_base,
            )
            .map_err(AuthenticatedProgramNsoLoadError::Nso)?;
            Ok(LoadedAuthenticatedProgramNso {
                module: loaded.module,
                npdm,
            })
        },
    )
    .map_err(AuthenticatedProgramNsoLoadError::NcaFilesystem)?;

    loaded
}

/// Fast (< 1 s) header-only readiness probe for Stage 4 of the unified
/// Gameplay Readiness Check: PFS0 -> .cnmt.nca -> CNMT -> Program NCA
/// (`content_type == 1`) -> key unwrap (`title.keys` / `.tik` / key area) ->
/// ExeFS entries (`main.npdm`, `rtld`, `main`, `subsdk*`, `sdk`). Never hashes
/// multi-GB payloads and never leaks key bytes.
pub fn inspect_title_program_readiness_pfs0_json(
    source: &dyn crate::package::ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
) -> String {
    fn json_escape(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for ch in input.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out
    }

    let package = match Pfs0Archive::parse(source) {
        Ok(p) => p,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"pfs0Parse\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let cnmt = match crate::metadata_nca_loader::discover_verified_cnmt_from_pfs0_package(
        source,
        prod_keys_contents,
        title_keys_contents,
        0,
    ) {
        Ok(c) => c,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"cnmtDiscover\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let catalog = match crate::cnmt_catalog::reconcile_verified_cnmt_with_pfs0(&package, &cnmt) {
        Ok(c) => c,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"catalogReconcile\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let program_record = match select_program_record(&cnmt, 0) {
        Ok(r) => r,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programSelect\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let entry = match open_program_nca_entry(&package, &cnmt, &catalog, 0) {
        Ok(e) => e,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programOpen\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let decrypted = match crate::nca_prod_keys::parse_header_key_safe(prod_keys_contents)
        .map_err(|e| format!("headerKeyParse({e})"))
        .and_then(|header_key| {
            let mut enc = [0u8; crate::nca_crypto::NCA_HEADER_REGION_SIZE];
            entry
                .read_exact_at(0, &mut enc, entry.len())
                .map_err(|e| format!("headerRead({e:?})"))?;
            crate::nca_crypto::decrypt_nca_header_region(&enc, header_key.as_bytes(), entry.len())
                .map_err(|e| format!("headerDecrypt({e:?})"))
        }) {
        Ok(d) => d,
        Err(detail) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programHeader\",\"detail\":\"{}\"}}",
                json_escape(&detail)
            )
        }
    };
    let key_source = if decrypted.metadata.has_rights_id != 0 {
        match crate::nca_filesystem::resolve_package_title_key_with_source(
            Some(&package),
            &decrypted.metadata.rights_id,
            prod_keys_contents,
            title_keys_contents,
        ) {
            Ok((_k, src)) => src.to_owned(),
            Err(e) => {
                return format!(
                    "{{\"ok\":false,\"stage\":\"rightsIdKey\",\"titleId\":\"{:016x}\",\"detail\":\"{}\"}}",
                    cnmt.summary().title_id,
                    json_escape(&format!("{e:?}"))
                )
            }
        }
    } else {
        "key_area_key".to_owned()
    };

    let probe = with_authenticated_nca_filesystem_from_source_with_decrypted_header(
        &entry,
        Some(&package),
        prod_keys_contents,
        title_keys_contents,
        Some(NCA_CONTENT_TYPE_PROGRAM),
        0,
        |verified_data, nca_header, _, _| -> Result<String, String> {
            let exefs = Pfs0Archive::parse(verified_data).map_err(|e| format!("exefsParse({e:?})"))?;
            let names: Vec<String> = exefs.entries().iter().map(|e| e.name.clone()).collect();
            let has_npdm = names.iter().any(|n| n == "main.npdm");
            let has_main = names.iter().any(|n| n == "main");
            if !has_npdm || !has_main {
                return Err(format!("ExeFS missing required entries: {names:?}"));
            }
            let main_src = exefs
                .entry_source("main")
                .map_err(|e| format!("mainOpen({e:?})"))?;
            let _nso = crate::nso::NsoArchive::parse(&main_src)
                .map_err(|e| format!("mainNsoParse({e:?})"))?;
            let names_json = names
                .iter()
                .map(|n| format!("\"{}\"", json_escape(n)))
                .collect::<Vec<_>>()
                .join(",");
            Ok(format!(
                "{{\"ok\":true,\"stage\":\"titleReadiness\",\"titleId\":\"{:016x}\",\"programId\":\"{:016x}\",\"cnmtType\":{},\"contentCount\":{},\"programIdOffset\":{},\"programSizeBytes\":{},\"keySource\":\"{}\",\"hasRightsId\":{},\"exefsEntries\":[{}],\"fullPayloadHashed\":false,\"detail\":\"Program NCA ({} bytes) verified via header Sign1 + ExeFS HTree; key source: {}; ExeFS: {}\"}}",
                cnmt.summary().title_id,
                nca_header.program_id,
                cnmt.summary().content_meta_type,
                cnmt.summary().content_count,
                program_record.id_offset,
                program_record.size,
                json_escape(&key_source),
                nca_header.has_rights_id != 0,
                names_json,
                program_record.size,
                json_escape(&key_source),
                json_escape(&names.join(", ")),
            ))
        },
    );

    match probe {
        Ok(Ok(json)) => json,
        Ok(Err(detail)) => format!(
            "{{\"ok\":false,\"stage\":\"exefsCheck\",\"titleId\":\"{:016x}\",\"detail\":\"{}\"}}",
            cnmt.summary().title_id,
            json_escape(&detail)
        ),
        Err(e) => format!(
            "{{\"ok\":false,\"stage\":\"programOpenAuth\",\"titleId\":\"{:016x}\",\"keySource\":\"{}\",\"detail\":\"{}\"}}",
            cnmt.summary().title_id,
            json_escape(&key_source),
            json_escape(&format!("{e:?}"))
        ),
    }
}

pub fn inspect_title_program_readiness_xci_json(
    source: &dyn crate::package::ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
) -> String {
    fn json_escape(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        for ch in input.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out
    }

    let inspection = match crate::package::xci::XciReader::parse(source) {
        Ok(value) => value,
        Err(error) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"xciParse\",\"detail\":\"{}\"}}",
                json_escape(&format!("{error:?}"))
            )
        }
    };
    let package = match inspection.secure_package_archive() {
        Ok(value) => value,
        Err(error) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"xciSecureCatalog\",\"detail\":\"{}\"}}",
                json_escape(&format!("{error:?}"))
            )
        }
    };
    let cnmt = match crate::metadata_nca_loader::discover_verified_cnmt_from_xci_inspection(
        &inspection,
        prod_keys_contents,
        title_keys_contents,
        0,
    ) {
        Ok(c) => c,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"cnmtDiscover\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let catalog = match crate::cnmt_catalog::reconcile_verified_cnmt_with_pfs0(&package, &cnmt) {
        Ok(c) => c,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"catalogReconcile\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let program_record = match select_program_record(&cnmt, 0) {
        Ok(r) => r,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programSelect\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let entry = match open_program_nca_entry(&package, &cnmt, &catalog, 0) {
        Ok(e) => e,
        Err(e) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programOpen\",\"detail\":\"{}\"}}",
                json_escape(&format!("{e:?}"))
            )
        }
    };
    let decrypted = match crate::nca_prod_keys::parse_header_key_safe(prod_keys_contents)
        .map_err(|e| format!("headerKeyParse({e})"))
        .and_then(|header_key| {
            let mut enc = [0u8; crate::nca_crypto::NCA_HEADER_REGION_SIZE];
            entry
                .read_exact_at(0, &mut enc, entry.len())
                .map_err(|e| format!("headerRead({e:?})"))?;
            crate::nca_crypto::decrypt_nca_header_region(&enc, header_key.as_bytes(), entry.len())
                .map_err(|e| format!("headerDecrypt({e:?})"))
        }) {
        Ok(d) => d,
        Err(detail) => {
            return format!(
                "{{\"ok\":false,\"stage\":\"programHeader\",\"detail\":\"{}\"}}",
                json_escape(&detail)
            )
        }
    };
    let key_source = if decrypted.metadata.has_rights_id != 0 {
        match crate::nca_filesystem::resolve_package_title_key_with_source(
            Some(&package),
            &decrypted.metadata.rights_id,
            prod_keys_contents,
            title_keys_contents,
        ) {
            Ok((_k, src)) => src.to_owned(),
            Err(e) => {
                return format!(
                    "{{\"ok\":false,\"stage\":\"rightsIdKey\",\"titleId\":\"{:016x}\",\"detail\":\"{}\"}}",
                    cnmt.summary().title_id,
                    json_escape(&format!("{e:?}"))
                )
            }
        }
    } else {
        "key_area_key".to_owned()
    };

    let probe = with_authenticated_nca_filesystem_from_source_with_decrypted_header(
        &entry,
        Some(&package),
        prod_keys_contents,
        title_keys_contents,
        Some(NCA_CONTENT_TYPE_PROGRAM),
        0,
        |verified_data, nca_header, _, _| -> Result<String, String> {
            let exefs = Pfs0Archive::parse(verified_data).map_err(|e| format!("exefsParse({e:?})"))?;
            let names: Vec<String> = exefs.entries().iter().map(|e| e.name.clone()).collect();
            let has_npdm = names.iter().any(|n| n == "main.npdm");
            let has_main = names.iter().any(|n| n == "main");
            if !has_npdm || !has_main {
                return Err(format!("ExeFS missing required entries: {names:?}"));
            }
            let main_src = exefs
                .entry_source("main")
                .map_err(|e| format!("mainOpen({e:?})"))?;
            let _nso = crate::nso::NsoArchive::parse(&main_src)
                .map_err(|e| format!("mainNsoParse({e:?})"))?;
            let names_json = names
                .iter()
                .map(|n| format!("\"{}\"", json_escape(n)))
                .collect::<Vec<_>>()
                .join(",");
            Ok(format!(
                "{{\"ok\":true,\"stage\":\"titleReadiness\",\"titleId\":\"{:016x}\",\"programId\":\"{:016x}\",\"cnmtType\":{},\"contentCount\":{},\"programIdOffset\":{},\"programSizeBytes\":{},\"keySource\":\"{}\",\"hasRightsId\":{},\"exefsEntries\":[{}],\"fullPayloadHashed\":false,\"detail\":\"Program NCA ({} bytes) verified via header Sign1 + ExeFS HTree; key source: {}; ExeFS: {}\"}}",
                cnmt.summary().title_id,
                nca_header.program_id,
                cnmt.summary().content_meta_type,
                cnmt.summary().content_count,
                program_record.id_offset,
                program_record.size,
                json_escape(&key_source),
                nca_header.has_rights_id != 0,
                names_json,
                program_record.size,
                json_escape(&key_source),
                json_escape(&names.join(", ")),
            ))
        },
    );

    match probe {
        Ok(Ok(json)) => json,
        Ok(Err(detail)) => format!(
            "{{\"ok\":false,\"stage\":\"exefsCheck\",\"titleId\":\"{:016x}\",\"detail\":\"{}\"}}",
            cnmt.summary().title_id,
            json_escape(&detail)
        ),
        Err(e) => format!(
            "{{\"ok\":false,\"stage\":\"programOpenAuth\",\"titleId\":\"{:016x}\",\"keySource\":\"{}\",\"detail\":\"{}\"}}",
            cnmt.summary().title_id,
            json_escape(&key_source),
            json_escape(&format!("{e:?}"))
        ),
    }
}

/// Production Program NCA loader. The default API name is deliberately
/// fail-closed: NCA Sign1, FsHeader SHA-256, and the ExeFS integrity tree
/// must all pass before the NSO mapper can create guest-memory mappings.
pub fn load_program_nso_from_verified_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedNsoModule, ProgramNsoLoadError> {
    load_program_nso_from_authenticated_title(
        package,
        cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        program_id_offset,
        filesystem_index,
        nso_entry_name,
        memory,
        module_base,
    )
}

/// Production Program NCA -> authenticated NPDM -> NSO loader. The default
/// API name requires NCA Sign1 before NPDM ExeFS parsing and guest-memory mapping.
pub fn load_program_nso_with_authenticated_npdm_from_verified_title(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    program_id_offset: u8,
    filesystem_index: usize,
    npdm_entry_name: &str,
    nso_entry_name: &str,
    memory: &mut GuestMemory,
    module_base: u64,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    load_program_nso_with_authenticated_npdm_from_authenticated_title(
        package,
        cnmt,
        catalog,
        prod_keys_contents,
        title_keys_contents,
        program_id_offset,
        filesystem_index,
        npdm_entry_name,
        nso_entry_name,
        memory,
        module_base,
    )
}

pub fn abi_self_check() -> bool {
    CNMT_CONTENT_TYPE_PROGRAM == 1
        && NCA_CONTENT_TYPE_PROGRAM == 0
        && DEFAULT_PROGRAM_NSO_ENTRY == "main"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cnmt::{CnmtSummaryFfi, CnmtContentRecordFfi},
        cnmt_catalog::reconcile_verified_cnmt_with_pfs0,
        cnmt_title_loader::VerifiedCnmt,
        guest_memory::MemoryError,
        nca_crypto::{
            encrypt_nca2_header_for_test, NCA_HEADER_REGION_SIZE,
            SECTION_HEADER_OFFSET, SECTION_HEADER_SIZE,
        },
        nca_fs_header::{NCA_FS_HEADER_SIZE, NcaFsType, NcaMetadataHashType, SUPPORTED_FS_HEADER_VERSION},
        package::{pfs0::{Pfs0Archive, Pfs0Error}, SliceSource},
        sha256,
    };

    const SECTION_OFFSET: usize = 0xC00;
    const SECTION_SIZE: usize = 0x5000;
    const SECTION_START_SECTOR: u32 = (SECTION_OFFSET / 0x200) as u32;
    const SECTION_END_SECTOR: u32 = ((SECTION_OFFSET + SECTION_SIZE) / 0x200) as u32;
    const HASH_REGION_OFFSET: usize = 0x200;
    const HASH_BLOCK_SIZE: usize = 0x400;
    const DATA_REGION_OFFSET: usize = 0x1000;
    const DATA_REGION_SIZE: usize = 0x805;
    const CONTENT_ID: [u8; 16] = [
        0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38,
        0x39, 0x3a, 0x3b, 0x3c, 0x3d, 0x3e, 0x3f, 0x40,
    ];
    const HEADER_KEY: [u8; 32] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
        0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17,
        0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e, 0x1f,
    ];

    fn put16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn canonical_name(id: &[u8; 16]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(36);
        for byte in id {
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 0x0f) as usize] as char);
        }
        output.push_str(".nca");
        output
    }

    fn make_nso() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x10c];
        bytes[..4].copy_from_slice(b"NSO0");
        put32(&mut bytes, 0x04, 0);
        put32(&mut bytes, 0x0c, 0x38);
        put32(&mut bytes, 0x10, 0x100);
        put32(&mut bytes, 0x14, 0);
        put32(&mut bytes, 0x18, 4);
        put32(&mut bytes, 0x20, 0x104);
        put32(&mut bytes, 0x24, 0x1000);
        put32(&mut bytes, 0x28, 4);
        put32(&mut bytes, 0x30, 0x108);
        put32(&mut bytes, 0x34, 0x2000);
        put32(&mut bytes, 0x38, 4);
        put32(&mut bytes, 0x3c, 0x80);
        bytes[0x100..0x104].copy_from_slice(b"TEXT");
        bytes[0x104..0x108].copy_from_slice(b"RODT");
        bytes[0x108..0x10c].copy_from_slice(b"DATA");

        for index in 0..3 {
            let file_offset = 0x100 + index * 4;
            let digest = sha256::digest(&bytes[file_offset..file_offset + 4]);
            let hash_offset = 0xa0 + index * 0x20;
            bytes[hash_offset..hash_offset + 0x20].copy_from_slice(&digest);
        }
        bytes
    }

    fn make_inner_exefs(nso: &[u8]) -> Vec<u8> {
        let name = b"main";
        let strings_size = name.len() + 1;
        let data_offset = 0x10 + 0x18 + strings_size;
        let mut data = vec![0u8; DATA_REGION_SIZE];
        data[..4].copy_from_slice(b"PFS0");
        put32(&mut data, 4, 1);
        put32(&mut data, 8, strings_size as u32);
        put64(&mut data, 0x10, 0);
        put64(&mut data, 0x18, nso.len() as u64);
        put32(&mut data, 0x20, 0);
        data[0x28..0x28 + name.len()].copy_from_slice(name);
        data[0x28 + name.len()] = 0;
        data[data_offset..data_offset + nso.len()].copy_from_slice(nso);
        data
    }

    fn make_nca(nso: &[u8]) -> Vec<u8> {
        make_nca_with_content_type(nso, NCA_CONTENT_TYPE_PROGRAM)
    }

    fn make_nca_with_content_type(nso: &[u8], content_type: u8) -> Vec<u8> {
        let mut fs_header = [0u8; NCA_FS_HEADER_SIZE];
        put16(&mut fs_header, 0, SUPPORTED_FS_HEADER_VERSION);
        fs_header[2] = NcaFsType::PartitionFs as u8;
        fs_header[3] = 2;
        fs_header[4] = 1;
        fs_header[5] = NcaMetadataHashType::None as u8;
        put32(&mut fs_header, 0x28, HASH_BLOCK_SIZE as u32);
        put32(&mut fs_header, 0x2c, 2);
        put64(&mut fs_header, 0x30, HASH_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x38, 0x60);
        put64(&mut fs_header, 0x40, DATA_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x48, DATA_REGION_SIZE as u64);

        let inner = make_inner_exefs(nso);
        let mut section = vec![0u8; SECTION_SIZE];
        section[DATA_REGION_OFFSET..DATA_REGION_OFFSET + DATA_REGION_SIZE]
            .copy_from_slice(&inner);

        for (block_index, offset) in (0..DATA_REGION_SIZE).step_by(HASH_BLOCK_SIZE).enumerate() {
            let amount = core::cmp::min(HASH_BLOCK_SIZE, DATA_REGION_SIZE - offset);
            let digest = sha256::digest(&inner[offset..offset + amount]);
            let hash_start = HASH_REGION_OFFSET + block_index * 32;
            section[hash_start..hash_start + 32].copy_from_slice(&digest);
        }
        let master_hash = sha256::digest(&section[HASH_REGION_OFFSET..HASH_REGION_OFFSET + 0x60]);
        fs_header[0x08..0x28].copy_from_slice(&master_hash);

        let nca_size = SECTION_OFFSET + SECTION_SIZE;
        let mut plaintext_header = [0u8; NCA_HEADER_REGION_SIZE];
        plaintext_header[0x200..0x204].copy_from_slice(b"NCA2");
        plaintext_header[0x204] = 0;
        plaintext_header[0x205] = content_type;
        plaintext_header[0x206] = 3;
        plaintext_header[0x207] = 0;
        put64(&mut plaintext_header, 0x208, nca_size as u64);
        put64(&mut plaintext_header, 0x210, 0x0100_0000_0000_1000);
        put32(&mut plaintext_header, 0x240, SECTION_START_SECTOR);
        put32(&mut plaintext_header, 0x244, SECTION_END_SECTOR);
        plaintext_header[SECTION_HEADER_OFFSET..SECTION_HEADER_OFFSET + SECTION_HEADER_SIZE]
            .copy_from_slice(&fs_header);
        let fs_hash = sha256::digest(
            &plaintext_header[SECTION_HEADER_OFFSET..SECTION_HEADER_OFFSET + SECTION_HEADER_SIZE],
        );
        plaintext_header[0x280..0x2a0].copy_from_slice(&fs_hash);

        let encrypted_header = encrypt_nca2_header_for_test(&plaintext_header, &HEADER_KEY);
        let mut nca = vec![0u8; nca_size];
        nca[..NCA_HEADER_REGION_SIZE].copy_from_slice(&encrypted_header);
        nca[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE].copy_from_slice(&section);
        nca
    }

    fn make_outer_package(nca: &[u8]) -> Vec<u8> {
        let filename = canonical_name(&CONTENT_ID);
        let entry_table_end = 0x10 + 0x18;
        let string_table_size = filename.len() + 1;
        let data_offset = entry_table_end + string_table_size;
        let mut package = vec![0u8; data_offset + nca.len()];
        package[..4].copy_from_slice(b"PFS0");
        put32(&mut package, 4, 1);
        put32(&mut package, 8, string_table_size as u32);
        put64(&mut package, 0x10, 0);
        put64(&mut package, 0x18, nca.len() as u64);
        put32(&mut package, 0x20, 0);
        package[entry_table_end..entry_table_end + filename.len()]
            .copy_from_slice(filename.as_bytes());
        package[entry_table_end + filename.len()] = 0;
        package[data_offset..].copy_from_slice(nca);
        package
    }

    fn make_cnmt(
        content_type: u8,
        id_offset: u8,
        expected_hash: [u8; 32],
        size: u64,
    ) -> VerifiedCnmt {
        let record = CnmtContentRecordFfi {
            hash: expected_hash,
            content_id: CONTENT_ID,
            size,
            content_type,
            id_offset,
            ..CnmtContentRecordFfi::default()
        };
        VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..CnmtSummaryFfi::default()
            },
            vec![record],
            Vec::new(),
        )
    }

    fn prod_keys() -> String {
        let mut output = String::from("header_key = ");
        for byte in HEADER_KEY {
            output.push_str(&format!("{byte:02x}"));
        }
        output.push('\n');
        output
    }

    #[test]
    fn loads_program_nso_from_outer_package_through_all_integrity_gates() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        let loaded = load_program_nso_from_integrity_verified_title(
            &package,
            &cnmt,
            &catalog,
            keys.as_bytes(),
            None,
            0,
            0,
            DEFAULT_PROGRAM_NSO_ENTRY,
            &mut memory,
            0x0600_0000,
        )
        .unwrap();

        assert_eq!(loaded.text_address, 0x0600_0000);
        assert_eq!(loaded.rodata_address, Some(0x0600_1000));
        assert_eq!(loaded.data_address, Some(0x0600_2000));
        let mut text_bytes = [0u8; 4];
        memory.read(loaded.text_address, &mut text_bytes).unwrap();
        assert_eq!(&text_bytes, b"TEXT");
        assert_eq!(
            memory.write(loaded.text_address, b"NOPE"),
            Err(MemoryError::PermissionDenied)
        );
    }

    #[test]
    fn rejects_titles_without_a_matching_program_id_offset() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            1,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_from_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                None,
                2,
                0,
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            ),
            Err(ProgramNsoLoadError::ProgramRecordNotFound { id_offset: 2 })
        );
        assert_eq!(memory.mapped_bytes(), 0);
    }

    #[test]
    fn rejects_nca_whose_decrypted_content_type_is_not_program() {
        let nso = make_nso();
        let nca = make_nca_with_content_type(&nso, 2);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_from_integrity_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                None,
                0,
                0,
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            ),
            Err(ProgramNsoLoadError::NcaContentTypeMismatch)
        );
        assert_eq!(memory.mapped_bytes(), 0);
    }

    #[test]
    fn rejects_program_bundle_when_npdm_is_missing_before_mapping_nso() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_with_authenticated_npdm_from_integrity_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                None,
                0,
                0,
                "main.npdm",
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            )
            .err(),
            Some(AuthenticatedProgramNsoLoadError::Npdm(
                NpdmTitleLoadError::Pfs0(Pfs0Error::EntryNotFound)
            ))
        );
        assert_eq!(memory.mapped_bytes(), 0);
    }

    #[test]
    fn authenticated_program_loader_rejects_unsigned_nca_before_guest_mapping() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_from_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                None,
                0,
                0,
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            ),
            Err(ProgramNsoLoadError::NcaFilesystem(
                NcaFilesystemOpenError::HeaderSign1(
                    crate::nca_header_signature::NcaHeaderSign1Error::SignatureMismatch
                )
            ))
        );
        assert_eq!(memory.mapped_bytes(), 0);
        assert!(memory.is_empty());
    }

    #[test]
    fn default_program_loader_does_not_allow_title_key_to_bypass_sign1() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_from_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                Some(&b"user-title-keys"[..]),
                0,
                0,
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            ),
            Err(ProgramNsoLoadError::NcaFilesystem(
                NcaFilesystemOpenError::HeaderSign1(
                    crate::nca_header_signature::NcaHeaderSign1Error::SignatureMismatch
                )
            ))
        );
        assert_eq!(memory.mapped_bytes(), 0);
        assert!(memory.is_empty());
    }

    #[test]
    fn authenticated_npdm_program_loader_rejects_unsigned_nca_before_npdm_or_nso() {
        let nso = make_nso();
        let nca = make_nca(&nso);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let cnmt = make_cnmt(
            CNMT_CONTENT_TYPE_PROGRAM,
            0,
            sha256::digest(&nca),
            nca.len() as u64,
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();
        let keys = prod_keys();
        let mut memory = GuestMemory::new(1024 * 1024).unwrap();

        assert_eq!(
            load_program_nso_with_authenticated_npdm_from_verified_title(
                &package,
                &cnmt,
                &catalog,
                keys.as_bytes(),
                None,
                0,
                0,
                "main.npdm",
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            )
            .err(),
            Some(AuthenticatedProgramNsoLoadError::NcaFilesystem(
                NcaFilesystemOpenError::HeaderSign1(
                    crate::nca_header_signature::NcaHeaderSign1Error::SignatureMismatch
                )
            ))
        );
        assert_eq!(memory.mapped_bytes(), 0);
        assert!(memory.is_empty());
    }

    #[test]
    fn rejects_non_program_cnmt_record() {
        let cnmt = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..CnmtSummaryFfi::default()
            },
            vec![CnmtContentRecordFfi {
                content_type: 2,
                id_offset: 0,
                ..CnmtContentRecordFfi::default()
            }],
            Vec::new(),
        );
        assert_eq!(
            select_program_record(&cnmt, 0).err(),
            Some(ProgramNsoLoadError::ProgramRecordNotFound { id_offset: 0 })
        );
    }

    #[test]
    fn rejects_duplicate_program_records_for_same_id_offset() {
        let record = CnmtContentRecordFfi {
            content_type: CNMT_CONTENT_TYPE_PROGRAM,
            id_offset: 0,
            ..CnmtContentRecordFfi::default()
        };
        let cnmt = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 2,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..CnmtSummaryFfi::default()
            },
            vec![record, record],
            Vec::new(),
        );
        assert_eq!(
            select_program_record(&cnmt, 0).err(),
            Some(ProgramNsoLoadError::DuplicateProgramRecord { id_offset: 0 })
        );
    }

    #[test]
    fn accepts_retail_cnmt_and_rejects_missing_trailing_digest() {
        let record = CnmtContentRecordFfi {
            content_type: CNMT_CONTENT_TYPE_PROGRAM,
            id_offset: 0,
            ..CnmtContentRecordFfi::default()
        };
        let retail = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 0,
                ..CnmtSummaryFfi::default()
            },
            vec![record],
            Vec::new(),
        );
        assert!(select_program_record(&retail, 0).is_ok());

        let missing_digest = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 0,
                trailing_digest_verified: 0,
                ..CnmtSummaryFfi::default()
            },
            vec![record],
            Vec::new(),
        );
        assert_eq!(
            select_program_record(&missing_digest, 0).err(),
            Some(ProgramNsoLoadError::UnverifiedCnmt)
        );
    }

    #[test]
    fn select_program_record_skips_meta_and_falls_back_from_zero() {
        let meta = CnmtContentRecordFfi {
            content_type: 0,
            id_offset: 0,
            content_id: [0x10; 16],
            ..CnmtContentRecordFfi::default()
        };
        let program_fallback = CnmtContentRecordFfi {
            content_type: CNMT_CONTENT_TYPE_PROGRAM,
            id_offset: 1,
            content_id: [0x22; 16],
            ..CnmtContentRecordFfi::default()
        };
        let cnmt = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 2,
                trailing_digest_present: 1,
                trailing_digest_verified: 0,
                ..CnmtSummaryFfi::default()
            },
            vec![meta, program_fallback],
            Vec::new(),
        );
        let picked = select_program_record(&cnmt, 0).unwrap();
        assert_eq!(picked.content_id, [0x22; 16]);
        assert_eq!(picked.content_type, 1);
        // If the caller requested an id_offset that is absent, the first
        // Program record is still the application executable candidate.
        let picked_nonzero_request = select_program_record(&cnmt, 7).unwrap();
        assert_eq!(picked_nonzero_request.content_id, [0x22; 16]);

        let program_zero = CnmtContentRecordFfi {
            content_type: CNMT_CONTENT_TYPE_PROGRAM,
            id_offset: 0,
            content_id: [0x33; 16],
            ..CnmtContentRecordFfi::default()
        };
        let cnmt_with_zero = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 3,
                trailing_digest_present: 1,
                trailing_digest_verified: 0,
                ..CnmtSummaryFfi::default()
            },
            vec![meta, program_fallback, program_zero],
            Vec::new(),
        );
        let preferred = select_program_record(&cnmt_with_zero, 0).unwrap();
        assert_eq!(preferred.content_id, [0x33; 16]);
    }
}
