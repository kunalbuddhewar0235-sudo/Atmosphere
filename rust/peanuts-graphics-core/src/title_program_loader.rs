//! End-to-end Rust loader from verified title metadata to a mapped program NSO.
//!
//! Select a program record from a digest-verified CNMT, confirm the catalog
//! points to that exact record, stream-check the NCA against its CNMT SHA-256,
//! verify production NCA Sign1 on the strict APIs, check the filesystem tree,
//! authenticate NPDM ACID, verify NCA Sign2, and transactionally map the full
//! Horizon ExeFS NSO module set. Relocation and dynamic symbol resolution are
//! left to the guest rtld after all canonical modules are mapped.

use crate::{
    cnmt::CnmtContentRecordFfi,
    cnmt_catalog::{
        CnmtHashMatchedNcaEntry, NcaContentHashError, VerifiedPackageCatalog,
    },
    cnmt_title_loader::{VerifiedCnmt, VerifiedCnmtDigestStatus},
    guest_memory::GuestMemory,
    guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation},
    nca_filesystem::{
        inspect_nca_header_metadata, with_authenticated_nca_filesystem,
        with_authenticated_nca_filesystem_with_title_keys,
        with_authenticated_nca_filesystem_with_decrypted_header,
        with_authenticated_nca_filesystem_with_title_keys_and_decrypted_header,
        with_authenticated_nca_filesystem_with_decrypted_header_and_memory_pools,
        with_authenticated_nca_filesystem_with_title_keys_and_decrypted_header_and_memory_pools,
        with_authenticated_nca_filesystem_with_ticket_and_decrypted_header_and_memory_pools,
        with_authenticated_nca_filesystem_with_ticket_key_candidate_and_decrypted_header_and_memory_pools,
        NcaFilesystemOpenError,
    },
    npdm::AuthenticatedNpdmMetadata,
    npdm_title_loader::{
        load_authenticated_npdm_from_verified_exefs,
        load_authenticated_npdm_from_verified_exefs_with_memory_pools,
        NpdmTitleLoadError,
    },
    nso_loader::LoadedNsoModule,
    nso_title_loader::{
        load_nso_entry_with_mod0_from_verified_nca_pfs0,
        load_nso_module_set_from_verified_nca_pfs0,
        load_nso_module_set_from_verified_nca_pfs0_and_memory_pools,
        NsoTitleLoadError,
    },
    package::pfs0::{Pfs0Archive, Pfs0Error},
    ticket::{parse_ticket, MAXIMUM_TICKET_FILE_SIZE},
    ticket_pki::MAXIMUM_CERTIFICATE_CHAIN_BYTES,
};

#[cfg(test)]
use crate::nso_title_loader::load_nso_entry_from_verified_nca_pfs0;

#[cfg(test)]
use crate::nca_filesystem::{
    with_verified_nca_filesystem, with_verified_nca_filesystem_with_title_keys,
};

/// CNMT PackagedContentInfo content type for a Program NCA.
/// Switch CNMT uses Meta=0, Program=1, Data=2, Control=3.
pub const CNMT_CONTENT_TYPE_PROGRAM: u8 = 1;
/// NCA main-header content type for a Program NCA (a separate enum from CNMT).
pub const NCA_CONTENT_TYPE_PROGRAM: u8 = 0;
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

/// Accept only one of the two provenance states emitted by the CNMT loader.
/// A production-inherited digest is usable only when it came through the
/// authenticated Meta-NCA capability path; it is never relabeled as a local
/// digest match. The enclosing Meta-NCA Sign1 and section HTree checks are
/// prerequisites enforced before VerifiedCnmt can be constructed.
fn cnmt_digest_evidence_is_authenticated(cnmt: &VerifiedCnmt) -> bool {
    let summary = cnmt.summary();
    if summary.trailing_digest_present != 1 {
        return false;
    }

    match cnmt.digest_status() {
        VerifiedCnmtDigestStatus::LocallyVerified => {
            summary.trailing_digest_verified == 1 && cnmt.digest_evidence().matches
        }
        VerifiedCnmtDigestStatus::InheritedDevelopmentDigest => {
            summary.trailing_digest_verified == 0 && !cnmt.digest_evidence().matches
        }
    }
}

fn select_program_record(
    cnmt: &VerifiedCnmt,
    id_offset: u8,
) -> Result<&CnmtContentRecordFfi, ProgramNsoLoadError> {
    let summary = cnmt.summary();
    if !cnmt_digest_evidence_is_authenticated(cnmt) {
        return Err(ProgramNsoLoadError::UnverifiedCnmt);
    }
    if cnmt.content_records().len() != summary.content_count {
        return Err(ProgramNsoLoadError::MetadataRecordCountMismatch);
    }

    let mut selected = None;
    for record in cnmt.content_records() {
        if record.content_type != CNMT_CONTENT_TYPE_PROGRAM || record.id_offset != id_offset {
            continue;
        }
        if selected.is_some() {
            return Err(ProgramNsoLoadError::DuplicateProgramRecord { id_offset });
        }
        selected = Some(record);
    }

    selected.ok_or(ProgramNsoLoadError::ProgramRecordNotFound { id_offset })
}

/// Loaded program executable together with its opaque authenticated NPDM
/// policy. The NPDM result cannot be fabricated by filling raw metadata fields.
pub struct LoadedAuthenticatedProgramNso {
    /// First module in the Horizon autoload order (rtld, or main if no rtld).
    pub module: LoadedNsoModule,
    /// Remaining autoloaded modules in canonical order after the entry module.
    pub additional_modules: Vec<LoadedNsoModule>,
    pub npdm: AuthenticatedNpdmMetadata,
    /// True only when an RSA SignatureOutOfRange ticket was used as an
    /// untrusted key candidate and NCA Sign1, Rights ID, and section HTree
    /// validation subsequently succeeded. This never means the ticket was
    /// authenticated.
    pub ticket_key_candidate_used: bool,
}

impl LoadedAuthenticatedProgramNso {
    pub fn module_count(&self) -> usize {
        1 + self.additional_modules.len()
    }

    pub fn modules(&self) -> impl Iterator<Item = &LoadedNsoModule> {
        std::iter::once(&self.module).chain(self.additional_modules.iter())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticatedProgramNsoLoadError {
    Program(ProgramNsoLoadError),
    NcaFilesystem(NcaFilesystemOpenError),
    Npdm(NpdmTitleLoadError),
    NcaHeaderSign2(crate::nca_header_signature::NcaHeaderSign2Error),
    Nso(NsoTitleLoadError),
    NcaContentTypeMismatch,
    EmbeddedTicket(EmbeddedTicketLoadError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbeddedTicketLoadError {
    NcaHeader(NcaFilesystemOpenError),
    TicketTooLarge,
    TicketParse(crate::ticket::TicketParseError),
    MultipleMatchingTickets,
    CertificateMissing,
    MultipleCertificates,
    CertificateTooLarge,
    Pfs0(Pfs0Error),
    MemoryPool(GuestMemoryPoolError),
}

struct EmbeddedTicketMaterial {
    ticket: Vec<u8>,
    certificate_chain: Vec<u8>,
    ticket_entry_name: String,
    certificate_entry_name: String,
    rights_id_hex: String,
    ticket_issuer: String,
    _ticket_reservation: PoolReservation,
    _certificate_reservation: PoolReservation,
}

fn format_rights_id_hex(rights_id: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(32);
    for byte in rights_id {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn ticket_issuer_for_diagnostics(issuer: &[u8; 0x40]) -> String {
    let end = issuer.iter().position(|byte| *byte == 0).unwrap_or(issuer.len());
    core::str::from_utf8(&issuer[..end])
        .unwrap_or("<invalid-utf8>")
        .to_owned()
}

fn has_package_extension(name: &str, extension: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case(extension))
}

/// NSP ticket and certificate files are paired by their Rights-ID filename
/// stem. This is association metadata only: the ticket Rights ID and complete
/// certificate signature chain are still verified cryptographically.
fn ticket_certificate_stems_match(ticket_name: &str, certificate_name: &str) -> bool {
    let Some((ticket_stem, ticket_extension)) = ticket_name.rsplit_once('.') else {
        return false;
    };
    let Some((certificate_stem, certificate_extension)) =
        certificate_name.rsplit_once('.')
    else {
        return false;
    };
    ticket_extension.eq_ignore_ascii_case("tik")
        && certificate_extension.eq_ignore_ascii_case("cert")
        && ticket_stem.eq_ignore_ascii_case(certificate_stem)
}

/// Find only a ticket whose embedded Rights ID matches the decrypted Program
/// NCA header. File names are not treated as key identity. All ticket and
/// certificate bytes are bounded and charged to the title's System pool.
fn read_matching_embedded_ticket(
    ticket_packages: &[&Pfs0Archive<'_>],
    program_nca: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    memory_pools: &GuestMemoryPools,
) -> Result<Option<EmbeddedTicketMaterial>, EmbeddedTicketLoadError> {
    let (nca_header, _) = inspect_nca_header_metadata(program_nca, prod_keys_contents)
        .map_err(EmbeddedTicketLoadError::NcaHeader)?;
    if nca_header.has_rights_id == 0 {
        return Ok(None);
    }

    // The selected Program NCA may live in the update NSP while the matching
    // ticket/certificate pair remains in the base NSP. Search the explicitly
    // supplied package sources, but never mix a ticket with another package's
    // certificate chain.
    let mut selected_ticket: Option<(
        usize,
        usize,
        Vec<u8>,
        PoolReservation,
        String,
        String,
    )> = None;
    for (package_index, ticket_package) in ticket_packages.iter().enumerate() {
        for (entry_index, entry) in ticket_package.entries().iter().enumerate() {
            if !has_package_extension(&entry.name, "tik") {
                continue;
            }
            if entry.size == 0 || entry.size > MAXIMUM_TICKET_FILE_SIZE as u64 {
                return Err(EmbeddedTicketLoadError::TicketTooLarge);
            }

            let reservation = memory_pools
                .reserve_system_temporary(entry.size)
                .map_err(EmbeddedTicketLoadError::MemoryPool)?;
            let bytes = ticket_package
                .read_entry(&entry.name, MAXIMUM_TICKET_FILE_SIZE as u64)
                .map_err(EmbeddedTicketLoadError::Pfs0)?;
            let parsed = parse_ticket(&bytes).map_err(EmbeddedTicketLoadError::TicketParse)?;
            if parsed.rights_id() == &nca_header.rights_id {
                if selected_ticket.is_some() {
                    return Err(EmbeddedTicketLoadError::MultipleMatchingTickets);
                }
                let rights_id_hex = format_rights_id_hex(parsed.rights_id());
                let ticket_issuer = ticket_issuer_for_diagnostics(parsed.issuer());
                selected_ticket = Some((
                    package_index,
                    entry_index,
                    bytes,
                    reservation,
                    rights_id_hex,
                    ticket_issuer,
                ));
            }
        }
    }

    let Some((
        package_index,
        ticket_entry_index,
        ticket,
        ticket_reservation,
        rights_id_hex,
        ticket_issuer,
    )) = selected_ticket else {
        return Ok(None);
    };
    let ticket_package = ticket_packages
        .get(package_index)
        .copied()
        .ok_or(EmbeddedTicketLoadError::Pfs0(Pfs0Error::EntryNotFound))?;
    let ticket_entry = ticket_package
        .entries()
        .get(ticket_entry_index)
        .ok_or(EmbeddedTicketLoadError::Pfs0(Pfs0Error::EntryNotFound))?;

    let mut certificate_entry = None;
    for entry in ticket_package.entries() {
        if ticket_certificate_stems_match(&ticket_entry.name, &entry.name) {
            if certificate_entry.is_some() {
                return Err(EmbeddedTicketLoadError::MultipleCertificates);
            }
            certificate_entry = Some(entry);
        }
    }
    let certificate_entry = certificate_entry.ok_or(EmbeddedTicketLoadError::CertificateMissing)?;
    if certificate_entry.size == 0
        || certificate_entry.size > MAXIMUM_CERTIFICATE_CHAIN_BYTES as u64
    {
        return Err(EmbeddedTicketLoadError::CertificateTooLarge);
    }

    let certificate_reservation = memory_pools
        .reserve_system_temporary(certificate_entry.size)
        .map_err(EmbeddedTicketLoadError::MemoryPool)?;
    let certificate_chain = ticket_package
        .read_entry(
            &certificate_entry.name,
            MAXIMUM_CERTIFICATE_CHAIN_BYTES as u64,
        )
        .map_err(EmbeddedTicketLoadError::Pfs0)?;

    Ok(Some(EmbeddedTicketMaterial {
        ticket,
        certificate_chain,
        ticket_entry_name: ticket_entry.name.clone(),
        certificate_entry_name: certificate_entry.name.clone(),
        rights_id_hex,
        ticket_issuer,
        _ticket_reservation: ticket_reservation,
        _certificate_reservation: certificate_reservation,
    }))
}

fn needs_title_key_or_ticket(error: &NcaFilesystemOpenError) -> bool {
    matches!(
        error,
        NcaFilesystemOpenError::RightsIdRequiresTitleKey
            | NcaFilesystemOpenError::TitleKeyLookupMissing { .. }
    )
}

fn verify_program_nca<'source>(
    package: &Pfs0Archive<'source>,
    cnmt: &VerifiedCnmt,
    catalog: &VerifiedPackageCatalog,
    program_id_offset: u8,
    memory_pools: Option<&GuestMemoryPools>,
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

    match memory_pools {
        Some(pools) => catalog.verify_nca_content_hash_default_with_memory_pools(
            package,
            &program_record.content_id,
            pools,
        ),
        None => catalog.verify_nca_content_hash_default(
            package,
            &program_record.content_id,
        ),
    }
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
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset, None)?;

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
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset, None)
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
        Ok(LoadedAuthenticatedProgramNso {
            module,
            additional_modules: Vec::new(),
            npdm,
            ticket_key_candidate_used: false,
        })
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
/// ExeFS NSO into guest memory. Symbol-based relocations fail closed. Rights-ID protected content requires the
/// explicit user-supplied title.keys mapping.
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
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset, None)?;

    let loaded = match title_keys_contents {
        Some(title_keys) => with_authenticated_nca_filesystem_with_title_keys(
            &matched,
            prod_keys_contents,
            title_keys,
            filesystem_index,
            |verified_data, nca_header, _| {
                if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                    return Err(ProgramNsoLoadError::NcaContentTypeMismatch);
                }
                load_nso_entry_with_mod0_from_verified_nca_pfs0(
                    verified_data,
                    nso_entry_name,
                    memory,
                    module_base,
                ).map(|loaded| loaded.module)
                .map_err(ProgramNsoLoadError::Nso)
            },
        ),
        None => with_authenticated_nca_filesystem(
            &matched,
            prod_keys_contents,
            filesystem_index,
            |verified_data, nca_header, _| {
                if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
                    return Err(ProgramNsoLoadError::NcaContentTypeMismatch);
                }
                load_nso_entry_with_mod0_from_verified_nca_pfs0(
                    verified_data,
                    nso_entry_name,
                    memory,
                    module_base,
                ).map(|loaded| loaded.module)
                .map_err(ProgramNsoLoadError::Nso)
            },
        ),
    }
    .map_err(ProgramNsoLoadError::NcaFilesystem)?;

    loaded
}

/// Production-oriented Program NCA -> authenticated NPDM -> NSO loader.
/// NCA Sign1 must pass before the verified ExeFS view is exposed. The NPDM
/// loader then authenticates ACID and binds ACI0.program_id to the NCA header
/// program ID before MOD0 discovery and transactional NSO mapping/relative
/// relocation can create guest mappings.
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
    load_program_nso_with_authenticated_npdm_from_authenticated_title_inner(
        package,
        &[package],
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
        None,
    )
}

pub fn load_program_nso_with_authenticated_npdm_from_authenticated_title_with_memory_pools(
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
    memory_pools: &GuestMemoryPools,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    load_program_nso_with_authenticated_npdm_from_authenticated_title_inner(
        package,
        &[package],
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
        Some(memory_pools),
    )
}

/// Authenticated Program loader which may search ticket/certificate pairs
/// in the base and update NSPs while loading the selected Program NCA.
pub fn load_program_nso_with_authenticated_npdm_from_authenticated_title_with_ticket_packages(
    package: &Pfs0Archive<'_>,
    ticket_packages: &[&Pfs0Archive<'_>],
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
    load_program_nso_with_authenticated_npdm_from_authenticated_title_inner(
        package,
        ticket_packages,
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
        None,
    )
}

/// Pool-aware authenticated Program loader which may search ticket/certificate
/// pairs in the base and update NSPs while loading the selected Program NCA
/// from exactly one package. Rights ID and same-package ticket/cert pairing
/// remain mandatory.
pub fn load_program_nso_with_authenticated_npdm_from_authenticated_title_with_memory_pools_and_ticket_packages(
    package: &Pfs0Archive<'_>,
    ticket_packages: &[&Pfs0Archive<'_>],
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
    memory_pools: &GuestMemoryPools,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    load_program_nso_with_authenticated_npdm_from_authenticated_title_inner(
        package,
        ticket_packages,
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
        Some(memory_pools),
    )
}

fn load_program_nso_with_authenticated_npdm_from_authenticated_title_inner(
    package: &Pfs0Archive<'_>,
    ticket_packages: &[&Pfs0Archive<'_>],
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
    memory_pools: Option<&GuestMemoryPools>,
) -> Result<LoadedAuthenticatedProgramNso, AuthenticatedProgramNsoLoadError> {
    let matched = verify_program_nca(package, cnmt, catalog, program_id_offset, memory_pools)
        .map_err(AuthenticatedProgramNsoLoadError::Program)?;

    let mut load_from_verified_data = |
        verified_data: &crate::nca_fs_header::NcaVerifiedDataSource<'_>,
        nca_header: crate::nca_main_header::NcaMainHeaderMetadataFfi,
        decrypted_main_header: &[u8],
    | {
        if nca_header.content_type != NCA_CONTENT_TYPE_PROGRAM {
            return Err(AuthenticatedProgramNsoLoadError::NcaContentTypeMismatch);
        }
        let npdm = match memory_pools {
            Some(pools) => load_authenticated_npdm_from_verified_exefs_with_memory_pools(
                verified_data,
                nca_header.program_id,
                npdm_entry_name,
                pools,
            ),
            None => load_authenticated_npdm_from_verified_exefs(
                verified_data,
                nca_header.program_id,
                npdm_entry_name,
            ),
        }
        .map_err(AuthenticatedProgramNsoLoadError::Npdm)?;
        crate::nca_header_signature::verify_nca_header_sign2_for_authenticated_header(
            decrypted_main_header,
            &npdm,
        )
        .map_err(AuthenticatedProgramNsoLoadError::NcaHeaderSign2)?;
        let loaded = match memory_pools {
            Some(pools) => load_nso_module_set_from_verified_nca_pfs0_and_memory_pools(
                verified_data,
                nso_entry_name,
                memory,
                module_base,
                pools,
                npdm.loads_browser_core_dlls(),
            ),
            None => load_nso_module_set_from_verified_nca_pfs0(
                verified_data,
                nso_entry_name,
                memory,
                module_base,
                npdm.loads_browser_core_dlls(),
            ),
        }
        .map_err(AuthenticatedProgramNsoLoadError::Nso)?;
        let mut modules = loaded.modules;
        if modules.is_empty() {
            return Err(AuthenticatedProgramNsoLoadError::Nso(
                NsoTitleLoadError::InvalidModuleSet,
            ));
        }
        let module = modules.remove(0);
        Ok(LoadedAuthenticatedProgramNso {
            module,
            additional_modules: modules,
            npdm,
            ticket_key_candidate_used: false,
        })
    };

    let loaded_result = match (title_keys_contents, memory_pools) {
        (Some(title_keys), Some(pools)) => {
            with_authenticated_nca_filesystem_with_title_keys_and_decrypted_header_and_memory_pools(
                &matched,
                prod_keys_contents,
                title_keys,
                filesystem_index,
                pools,
                |verified_data, nca_header, _, decrypted_main_header| {
                    load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                },
            )
        }
        (Some(title_keys), None) => {
            with_authenticated_nca_filesystem_with_title_keys_and_decrypted_header(
                &matched,
                prod_keys_contents,
                title_keys,
                filesystem_index,
                |verified_data, nca_header, _, decrypted_main_header| {
                    load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                },
            )
        }
        (None, Some(pools)) => {
            with_authenticated_nca_filesystem_with_decrypted_header_and_memory_pools(
                &matched,
                prod_keys_contents,
                filesystem_index,
                pools,
                |verified_data, nca_header, _, decrypted_main_header| {
                    load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                },
            )
        }
        (None, None) => {
            with_authenticated_nca_filesystem_with_decrypted_header(
                &matched,
                prod_keys_contents,
                filesystem_index,
                |verified_data, nca_header, _, decrypted_main_header| {
                    load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                },
            )
        }
    };

    let loaded_result = match loaded_result {
        Err(error) if needs_title_key_or_ticket(&error) => {
            let Some(pools) = memory_pools else {
                return Err(AuthenticatedProgramNsoLoadError::NcaFilesystem(error));
            };
            let material = match read_matching_embedded_ticket(
                ticket_packages,
                &matched,
                prod_keys_contents,
                pools,
            ) {
                Ok(Some(material)) => material,
                Ok(None) => {
                    return Err(AuthenticatedProgramNsoLoadError::NcaFilesystem(error));
                }
                Err(ticket_error) => {
                    return Err(AuthenticatedProgramNsoLoadError::EmbeddedTicket(ticket_error));
                }
            };

            let authenticated_ticket_open =
                with_authenticated_nca_filesystem_with_ticket_and_decrypted_header_and_memory_pools(
                    &matched,
                    prod_keys_contents,
                    &material.certificate_chain,
                    &material.ticket,
                    filesystem_index,
                    pools,
                    |verified_data, nca_header, _, decrypted_main_header| {
                        load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                    },
                );

            match authenticated_ticket_open {
                Err(NcaFilesystemOpenError::TicketAuthentication(
                    cause @ crate::ticket_pki::TicketPkiError::TicketSignatureVerificationFailedDetailed {
                        stage: crate::es_rsa::RsaVerificationError::PublicOperationFailed(
                            crate::es_rsa::RsaPublicOperationError::SignatureOutOfRange,
                        ),
                        ..
                    },
                )) => {
                    // Do not mark the ticket authenticated. Re-check the
                    // certificate chain and use its parsed key block only as a
                    // candidate; the candidate opener independently requires
                    // NCA Sign1, exact Rights ID, and a passing section HTree.
                    let _diagnosed_ticket_failure = cause;
                    with_authenticated_nca_filesystem_with_ticket_key_candidate_and_decrypted_header_and_memory_pools(
                        &matched,
                        prod_keys_contents,
                        &material.certificate_chain,
                        &material.ticket,
                        filesystem_index,
                        pools,
                        |verified_data, nca_header, _, decrypted_main_header| {
                            load_from_verified_data(verified_data, nca_header, decrypted_main_header)
                        },
                    )
                    .map(|loaded_result| {
                        loaded_result.map(|mut loaded| {
                            loaded.ticket_key_candidate_used = true;
                            loaded
                        })
                    })
                }
                other => other,
            }
            .map_err(|error| match error {
                NcaFilesystemOpenError::TicketAuthentication(cause) => {
                    NcaFilesystemOpenError::TicketAuthenticationContext {
                        cause,
                        ticket_file: material.ticket_entry_name.clone(),
                        certificate_file: material.certificate_entry_name.clone(),
                        rights_id_hex: material.rights_id_hex.clone(),
                        ticket_issuer: material.ticket_issuer.clone(),
                    }
                }
                other => other,
            })
        }
        other => other,
    };

    let loaded = loaded_result.map_err(AuthenticatedProgramNsoLoadError::NcaFilesystem)?;
    loaded
}

/// Production Program NCA loader. The default API name is deliberately
/// fail-closed: CNMT content hash, NCA Sign1 and the filesystem integrity tree
/// must all pass before the NSO mapper can create guest-memory mappings.
/// Rights-ID protected content requires an explicit user-supplied title.keys map.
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
    #[test]
    fn ticket_and_certificate_pairs_match_rights_id_stems_without_cross_pairing() {
        assert!(super::ticket_certificate_stems_match(
            "0100ABCD000000000000000000000011.tik",
            "0100ABCD000000000000000000000011.cert",
        ));
        assert!(super::ticket_certificate_stems_match(
            "0100abcd000000000000000000000011.TIK",
            "0100ABCD000000000000000000000011.CERT",
        ));
        assert!(!super::ticket_certificate_stems_match(
            "0100ABCD000000000000000000000011.tik",
            "0100ABCD000000000000000000000012.cert",
        ));
        assert!(!super::ticket_certificate_stems_match(
            "0100ABCD000000000000000000000011.tik",
            "0100ABCD000000000000000000000011.tik",
        ));
        assert!(!super::ticket_certificate_stems_match(
            "ticket",
            "ticket.cert",
        ));
    }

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
                0,
                0,
                DEFAULT_PROGRAM_NSO_ENTRY,
                &mut memory,
                0x0600_0000,
            ),
            Err(ProgramNsoLoadError::ProgramRecordNotFound { id_offset: 0 })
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

    fn cnmt_with_digest_status(
        digest_status: VerifiedCnmtDigestStatus,
        trailing_digest_verified: u8,
    ) -> VerifiedCnmt {
        let record = CnmtContentRecordFfi {
            content_type: CNMT_CONTENT_TYPE_PROGRAM,
            id_offset: 0,
            ..CnmtContentRecordFfi::default()
        };
        VerifiedCnmt::from_parts_for_tests_with_digest_status(
            CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified,
                ..CnmtSummaryFfi::default()
            },
            vec![record],
            Vec::new(),
            digest_status,
        )
    }

    #[test]
    fn accepts_production_inherited_digest_only_with_explicit_authenticated_provenance() {
        let cnmt = cnmt_with_digest_status(
            VerifiedCnmtDigestStatus::InheritedDevelopmentDigest,
            0,
        );
        let record = select_program_record(&cnmt, 0)
            .expect("authenticated production Meta-NCA may carry an inherited CNMT digest");
        assert_eq!(record.content_type, CNMT_CONTENT_TYPE_PROGRAM);
        assert_eq!(cnmt.summary().trailing_digest_verified, 0);
        assert!(!cnmt.digest_evidence().matches);
    }

    #[test]
    fn rejects_digest_status_and_legacy_summary_flag_disagreement() {
        let locally_verified_but_unmatched = cnmt_with_digest_status(
            VerifiedCnmtDigestStatus::LocallyVerified,
            0,
        );
        assert_eq!(
            select_program_record(&locally_verified_but_unmatched, 0).err(),
            Some(ProgramNsoLoadError::UnverifiedCnmt),
        );

        let inherited_but_marked_locally_verified = cnmt_with_digest_status(
            VerifiedCnmtDigestStatus::InheritedDevelopmentDigest,
            1,
        );
        assert_eq!(
            select_program_record(&inherited_but_marked_locally_verified, 0).err(),
            Some(ProgramNsoLoadError::UnverifiedCnmt),
        );
    }

    #[test]
    fn accepts_locally_verified_cnmt_with_matching_digest_evidence() {
        let cnmt = cnmt_with_digest_status(
            VerifiedCnmtDigestStatus::LocallyVerified,
            1,
        );
        assert!(cnmt.digest_evidence().matches);
        assert!(select_program_record(&cnmt, 0).is_ok());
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
}
