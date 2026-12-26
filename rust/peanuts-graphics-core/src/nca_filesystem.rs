//! Rust-only bridge from package-sourced or CNMT-hash-matched NCA entries to an
//! integrity-verified PartitionFS data view.
//!
//! This module decrypts and structurally validates the NCA header, selects one
//! supported contiguous PartitionFS section, creates plaintext random-access
//! reads (unencrypted, key-area AES-CTR, or explicit Rights-ID title-key AES-CTR),
//! and verifies the section's Hierarchical SHA-256 tree before handing a scoped
//! data view to the caller. Ticket-backed operation requires authenticated ES
//! signatures, exact Rights-ID matching and user-supplied common or personalized
//! title-key material. It does not derive platform keys from PRODINFO.

use core::cell::RefCell;
use zeroize::Zeroize;

use crate::{
    cnmt_catalog::CnmtHashMatchedNcaEntry,
    nca_crypto::{
        decrypt_aes_ctr_key, decrypt_nca_header_region, DecryptedNcaHeader, NcaCryptoError,
        SecretKey16, NCA_HEADER_REGION_SIZE, SECTION_HEADER_OFFSET, SECTION_HEADER_SIZE,
    },
    nca_ctr_reader::{NcaCtrReaderError, NcaCtrSectionSource},
    nca_fs_header::{
        parse_nca_fs_header, verify_nca_section_and_open_pfs0_with_detail, NcaEncryptionType,
        NcaFsHeaderError, NcaFsHeaderMetadata, NcaFsType, NcaSectionIntegrityFailure,
        NcaVerifiedDataSource, ENCRYPTION_AES_CTR, ENCRYPTION_NONE,
    },
    nca_main_header::NcaMainHeaderMetadataFfi,
    nca_prod_keys::{
        parse_header_key_safe, parse_key_area_access_key_safe, HEADER_KEY_BYTES,
        KEY_AREA_KEY_BYTES,
    },
    nca_section_integrity::{
        NcaFileSystemInfoFfi, ERROR_DATA_HASH_MISMATCH, ERROR_MASTER_HASH_MISMATCH,
    },
    nca_title_keys::{resolve_title_key, TitleKeyLookupError},
    package::{pfs0::Pfs0Archive, xci::XciInspection, ReadAt, SourceReadError},
    ticket::{parse_ticket, TicketParseError, MAXIMUM_TICKET_FILE_SIZE},
    ticket_keys::{
        decrypt_common_ticket_title_key, decrypt_common_ticket_title_key_for_revision,
        decrypt_common_ticket_title_key_from_parsed, decrypt_personalized_ticket_title_key,
        master_key_revision_from_common_key_id, TicketKeyError,
    },
    ticket_pki::{
        authenticate_ticket, parse_certificate_chain, parse_pki_root_modulus, AuthenticatedTicket,
        PkiRootKeyError, TicketPkiError, MAXIMUM_CERTIFICATE_CHAIN_BYTES,
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NcaFilesystemOpenError {
    SourceChanged,
    HeaderRead(SourceReadError),
    HeaderKeyParse(i32),
    KeyAreaAccessKeyParse(i32),
    HeaderCrypto(NcaCryptoError),
    HeaderSign1(crate::nca_header_signature::NcaHeaderSign1Error),
    FileSystemIndexOutOfRange,
    FileSystemMissing,
    FileSystemHeader(NcaFsHeaderError),
    UnsupportedEncryption(u8),
    RightsIdRequiresTitleKey,
    TicketRootKey(PkiRootKeyError),
    TicketCertificateChain(TicketPkiError),
    TicketParse(TicketParseError),
    TicketAuthentication(TicketPkiError),
    TicketRightsIdMismatch,
    TicketRequiresRightsId,
    TicketRequiresAesCtr,
    TicketKey(TicketKeyError),
    TitleKeyLookup(TitleKeyLookupError),
    KeyAreaUnwrap(NcaCryptoError),
    CtrReader(NcaCtrReaderError),
    SectionRangeInvalid,
    UnexpectedContentType { expected: u8, actual: u8 },
}

struct PlainNcaSectionSource<'a> {
    source: &'a dyn ReadAt,
    source_len: u64,
    section_offset: u64,
    section_size: u64,
}

impl<'a> PlainNcaSectionSource<'a> {
    fn new(
        source: &'a dyn ReadAt,
        fs_info: NcaFileSystemInfoFfi,
    ) -> Result<Self, NcaFilesystemOpenError> {
        if !source.is_stable() {
            return Err(NcaFilesystemOpenError::SourceChanged);
        }
        if fs_info.start_sector == 0 || fs_info.end_sector <= fs_info.start_sector {
            return Err(NcaFilesystemOpenError::SectionRangeInvalid);
        }

        let source_len = source.len();
        if !source.is_stable() || source.len() != source_len {
            return Err(NcaFilesystemOpenError::SourceChanged);
        }

        let section_offset = u64::from(fs_info.start_sector)
            .checked_mul(0x200)
            .ok_or(NcaFilesystemOpenError::SectionRangeInvalid)?;
        let section_size = u64::from(fs_info.end_sector - fs_info.start_sector)
            .checked_mul(0x200)
            .ok_or(NcaFilesystemOpenError::SectionRangeInvalid)?;
        let section_end = section_offset
            .checked_add(section_size)
            .ok_or(NcaFilesystemOpenError::SectionRangeInvalid)?;

        if section_size == 0 || section_end > source_len {
            return Err(NcaFilesystemOpenError::SectionRangeInvalid);
        }

        Ok(Self {
            source,
            source_len,
            section_offset,
            section_size,
        })
    }
}

impl ReadAt for PlainNcaSectionSource<'_> {
    fn len(&self) -> u64 {
        if self.is_stable() { self.section_size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.source.is_stable() && self.source.len() == self.source_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), SourceReadError> {
        <Self as ReadAt>::read_exact_at(self, offset, output, self.section_size)
    }

    /// Delegate a section-relative exact read to the underlying archive source.
    /// This preserves the source's before/after identity check without nesting
    /// the generic ReadAt::read_exact_at stability checks on each chunk.
    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), SourceReadError> {
        if expected_source_len != self.section_size {
            return Err(SourceReadError::SourceChanged);
        }
        let requested =
            u64::try_from(output.len()).map_err(|_| SourceReadError::OutOfBounds)?;
        if offset > self.section_size || requested > self.section_size - offset {
            return Err(SourceReadError::OutOfBounds);
        }
        let absolute = self
            .section_offset
            .checked_add(offset)
            .ok_or(SourceReadError::OutOfBounds)?;
        if let Err(error) = self.source.read_exact_at(absolute, output, self.source_len) {
            output.zeroize();
            return Err(error);
        }
        Ok(())
    }
}


fn read_and_decrypt_nca_header(
    entry: &dyn ReadAt,
    prod_keys_contents: &[u8],
) -> Result<DecryptedNcaHeader, NcaFilesystemOpenError> {
    if !entry.is_stable() {
        return Err(NcaFilesystemOpenError::SourceChanged);
    }

    let header_key =
        parse_header_key_safe(prod_keys_contents).map_err(NcaFilesystemOpenError::HeaderKeyParse)?;
    let mut encrypted_header = [0u8; NCA_HEADER_REGION_SIZE];
    entry
        .read_exact_at(0, &mut encrypted_header, entry.len())
        .map_err(NcaFilesystemOpenError::HeaderRead)?;

    let decrypted_result =
        decrypt_nca_header_region(&encrypted_header, header_key.as_bytes(), entry.len());
    encrypted_header.zeroize();

    let decrypted = decrypted_result.map_err(NcaFilesystemOpenError::HeaderCrypto)?;
    if !entry.is_stable() {
        return Err(NcaFilesystemOpenError::SourceChanged);
    }
    Ok(decrypted)
}

/// Read the decrypted NCA content type for candidate filtering only.
/// This is structural metadata, not authentication; callers must subsequently
/// use the authenticated filesystem opener before trusting any NCA contents.
pub(crate) fn inspect_nca_content_type(
    entry: &dyn ReadAt,
    prod_keys_contents: &[u8],
) -> Result<u8, NcaFilesystemOpenError> {
    let decrypted = read_and_decrypt_nca_header(entry, prod_keys_contents)?;
    Ok(decrypted.metadata.content_type)
}

/// NCA main header content-type value (`offset 0x205`) for Program NCAs.
/// Note: differs from CNMT `PackagedContentInfo` offset `0x36` where Program is `1`.
pub const NCA_CONTENT_TYPE_PROGRAM: u8 = 0;
pub const NCA_CONTENT_TYPE_META: u8 = 1;

/// Package container holding optional embedded `.tik` and `.cert` entries for
/// Rights-ID content-key recovery.
#[derive(Clone, Copy)]
pub(crate) enum PackageTicketSource<'a, 'b> {
    Pfs0(&'a Pfs0Archive<'b>),
    Xci(&'a XciInspection<'b>),
}

impl PackageTicketSource<'_, '_> {
    fn find_entry_case_insensitive(&self, expected: &str) -> Option<String> {
        match self {
            Self::Pfs0(pkg) => pkg
                .entries()
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(expected))
                .map(|e| e.name.clone()),
            Self::Xci(xci) => xci
                .secure_entries
                .iter()
                .find(|e| e.name.eq_ignore_ascii_case(expected))
                .map(|e| e.name.clone()),
        }
    }

    fn read_bounded_entry(&self, name: &str, max_bytes: usize) -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        match self {
            Self::Pfs0(pkg) => {
                let src = pkg.entry_source(name).ok()?;
                let len = usize::try_from(src.len()).ok()?;
                if len == 0 || len > max_bytes {
                    return None;
                }
                buf.try_reserve_exact(len).ok()?;
                buf.resize(len, 0);
                src.read_exact_at(0, &mut buf, src.len()).ok()?;
            }
            Self::Xci(xci) => {
                let src = xci.content_source(name).ok()?;
                let len = usize::try_from(src.len()).ok()?;
                if len == 0 || len > max_bytes {
                    return None;
                }
                buf.try_reserve_exact(len).ok()?;
                buf.resize(len, 0);
                src.read_exact_at(0, &mut buf, src.len()).ok()?;
            }
        }
        Some(buf)
    }
}

/// Non-secret diagnostic metadata captured when opening an NCA filesystem fails.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NcaOpenDiagnostic {
    pub integrity: Option<NcaSectionIntegrityFailure>,
    pub nca_proper_key_gen: u8,
    pub ticket_common_key_id: Option<u8>,
    pub title_keys_status: &'static str,
    pub attempted_sources: Vec<String>,
}

thread_local! {
    static LAST_NCA_OPEN_DIAG: RefCell<Option<NcaOpenDiagnostic>> = const { RefCell::new(None) };
}

pub(crate) fn clear_last_nca_open_diagnostic() {
    LAST_NCA_OPEN_DIAG.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

pub(crate) fn take_last_nca_open_diagnostic() -> Option<NcaOpenDiagnostic> {
    LAST_NCA_OPEN_DIAG.with(|slot| slot.borrow_mut().take())
}

pub(crate) fn format_last_nca_open_diagnostic_suffix() -> String {
    let Some(diag) = take_last_nca_open_diagnostic() else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(int_err) = diag.integrity {
        parts.push(format!(
            "integrityError={}, mismatchBlock={}, blocksVerified={}",
            int_err.error, int_err.mismatch_block_index, int_err.blocks_verified
        ));
    }
    if diag.nca_proper_key_gen != 0 {
        parts.push(format!("ncaProperKeyGen={}", diag.nca_proper_key_gen));
    }
    if let Some(ck_id) = diag.ticket_common_key_id {
        parts.push(format!("ticketCommonKeyId={ck_id}"));
    }
    if !diag.title_keys_status.is_empty() {
        parts.push(format!("titleKeys={}", diag.title_keys_status));
    }
    if !diag.attempted_sources.is_empty() {
        parts.push(format!("attempted=[{}]", diag.attempted_sources.join(", ")));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join("; "))
    }
}

fn format_rights_id_hex(rights_id: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for byte in rights_id {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(crate) struct ResolvedKeyCandidates {
    pub candidates: Vec<(SecretKey16, String)>,
    pub ticket_common_key_id: Option<u8>,
    pub title_keys_status: &'static str,
}

/// Collects candidate Rights-ID AES-CTR content keys in priority order:
/// 1. Explicit `title.keys` entry matching `rights_id`.
/// 2. Embedded `<rights_id>.tik` in the outer PFS0/XCI container decrypted via
///    `prod.keys` (PKI-verified first if `.cert` + root modulus exist, then
///    deduplicated candidate `titlekek_XX` revisions for 1-based vs 0-based
///    ticket `common_key_id` and NCA `proper_key_generation`).
///
/// Every candidate is still gated strictly by NCA Sign1 + FsHeader SHA-256 +
/// HTree integrity before any plaintext bytes are exposed.
pub(crate) fn resolve_package_title_key_candidates(
    package: Option<PackageTicketSource<'_, '_>>,
    rights_id: &[u8; 16],
    nca_proper_key_gen: u8,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
) -> Result<ResolvedKeyCandidates, NcaFilesystemOpenError> {
    let mut candidates: Vec<(SecretKey16, String)> = Vec::new();
    let mut title_keys_status = "none";
    let mut title_key_err: Option<TitleKeyLookupError> = None;

    if let Some(title_keys) = title_keys_contents {
        match resolve_title_key(title_keys, rights_id) {
            Ok(key) => {
                title_keys_status = "matched";
                candidates.push((key, "title.keys".to_owned()));
            }
            Err(TitleKeyLookupError::Missing) => {
                title_keys_status = "missing";
                if package.is_none() {
                    title_key_err = Some(TitleKeyLookupError::Missing);
                }
            }
            Err(err) => {
                title_keys_status = match err {
                    TitleKeyLookupError::InputTooLarge => "tooLarge",
                    TitleKeyLookupError::Duplicate => "duplicate",
                    TitleKeyLookupError::InvalidEntry => "invalidEntry",
                    TitleKeyLookupError::InvalidHex => "invalidHex",
                    TitleKeyLookupError::Missing => "missing",
                };
                title_key_err = Some(err);
            }
        }
    }

    let mut ticket_common_key_id = None;
    let mut last_ticket_err: Option<NcaFilesystemOpenError> = None;

    if let Some(pkg) = package {
        let expected_tik = format!("{}.tik", format_rights_id_hex(rights_id));
        let expected_cert = format!("{}.cert", format_rights_id_hex(rights_id));
        if let Some(tik_name) = pkg.find_entry_case_insensitive(&expected_tik) {
            if let Some(tik_bytes) = pkg.read_bounded_entry(&tik_name, MAXIMUM_TICKET_FILE_SIZE) {
                match parse_ticket(&tik_bytes) {
                    Ok(parsed_ticket) => {
                        if parsed_ticket.rights_id() != rights_id {
                            last_ticket_err = Some(NcaFilesystemOpenError::TicketRightsIdMismatch);
                        } else {
                            ticket_common_key_id = Some(parsed_ticket.common_key_id());
                            let mut pushed_pki = false;
                            if let Some(cert_name) = pkg.find_entry_case_insensitive(&expected_cert)
                            {
                                if let (Ok(root), Some(cert_bytes)) = (
                                    parse_pki_root_modulus(prod_keys_contents),
                                    pkg.read_bounded_entry(
                                        &cert_name,
                                        MAXIMUM_CERTIFICATE_CHAIN_BYTES,
                                    ),
                                ) {
                                    if let Ok(chain) = parse_certificate_chain(&cert_bytes) {
                                        if let Ok(auth_ticket) = authenticate_ticket(
                                            parse_ticket(&tik_bytes)
                                                .map_err(NcaFilesystemOpenError::TicketParse)?,
                                            &chain,
                                            &root,
                                        ) {
                                            if let Ok(key) = decrypt_common_ticket_title_key(
                                                &auth_ticket,
                                                prod_keys_contents,
                                            ) {
                                                candidates.push((
                                                    key,
                                                    "embedded .tik (PKI verified)".to_owned(),
                                                ));
                                                pushed_pki = true;
                                            }
                                        }
                                    }
                                }
                            }

                            let ck_id = parsed_ticket.common_key_id();
                            let revision_specs: [(u8, &str); 4] = [
                                (
                                    master_key_revision_from_common_key_id(ck_id),
                                    "embedded .tik + titlekek",
                                ),
                                (
                                    nca_proper_key_gen.saturating_sub(1),
                                    "embedded .tik + titlekek(nca-1)",
                                ),
                                (ck_id, "embedded .tik + titlekek(raw)"),
                                (nca_proper_key_gen, "embedded .tik + titlekek(nca)"),
                            ];
                            let mut seen_revs: Vec<u8> = Vec::with_capacity(4);
                            for (rev, label) in revision_specs {
                                if seen_revs.contains(&rev) {
                                    continue;
                                }
                                seen_revs.push(rev);
                                if rev == master_key_revision_from_common_key_id(ck_id) && pushed_pki
                                {
                                    continue;
                                }
                                match decrypt_common_ticket_title_key_for_revision(
                                    &parsed_ticket,
                                    prod_keys_contents,
                                    rev,
                                ) {
                                    Ok(key) => {
                                        candidates.push((key, format!("{label} rev={rev:02x}")));
                                    }
                                    Err(err) => {
                                        if last_ticket_err.is_none() {
                                            last_ticket_err =
                                                Some(NcaFilesystemOpenError::TicketKey(err));
                                        }
                                    }
                                }
                            }
                            if candidates.is_empty() && last_ticket_err.is_none() {
                                if let Err(err) = decrypt_common_ticket_title_key_from_parsed(
                                    &parsed_ticket,
                                    prod_keys_contents,
                                ) {
                                    last_ticket_err = Some(NcaFilesystemOpenError::TicketKey(err));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        last_ticket_err = Some(NcaFilesystemOpenError::TicketParse(err));
                    }
                }
            }
        }
    }

    if candidates.is_empty() {
        LAST_NCA_OPEN_DIAG.with(|slot| {
            *slot.borrow_mut() = Some(NcaOpenDiagnostic {
                integrity: None,
                nca_proper_key_gen,
                ticket_common_key_id,
                title_keys_status,
                attempted_sources: Vec::new(),
            });
        });
        if let Some(err) = last_ticket_err {
            return Err(err);
        }
        if package.is_none() {
            if let Some(err) = title_key_err {
                return Err(NcaFilesystemOpenError::TitleKeyLookup(err));
            }
        }
        return Err(NcaFilesystemOpenError::RightsIdRequiresTitleKey);
    }

    Ok(ResolvedKeyCandidates {
        candidates,
        ticket_common_key_id,
        title_keys_status,
    })
}

/// Resolves the primary Rights-ID AES-CTR content key from user-supplied
/// `title.keys` first, falling back to an embedded `<rights_id>.tik` in the
/// outer PFS0 container.
pub(crate) fn resolve_package_title_key_with_source(
    package: Option<&Pfs0Archive<'_>>,
    rights_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
) -> Result<(SecretKey16, String), NcaFilesystemOpenError> {
    let mut resolved = resolve_package_title_key_candidates(
        package.map(PackageTicketSource::Pfs0),
        rights_id,
        0,
        prod_keys_contents,
        title_keys_contents,
    )?;
    Ok(resolved.candidates.remove(0))
}

/// Opens a package-sourced NCA only when its decrypted header marks it as a
/// Meta NCA, then verifies production Sign1 and the selected filesystem's
/// hierarchical integrity tree. This path deliberately does not require a
/// CNMT hash match because the CNMT is the metadata being discovered.
pub(crate) fn with_authenticated_metadata_nca_filesystem_from_package_entry<R>(
    entry: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        title_keys_contents,
        None,
        None,
        true,
        Some(NCA_CONTENT_TYPE_META),
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

/// Opens one NCA filesystem selected by index and runs the caller only while
/// the verified data view and any AES-CTR key remain alive.
///
/// The closure returns an owned value R; the local verified view and section
/// reader cannot escape this call. Callbacks can parse the verified PFS0 data
/// and return owned CNMT/title metadata.
fn verify_and_consume<R>(
    entry: &dyn ReadAt,
    fs_header: &[u8],
    fs_info: NcaFileSystemInfoFfi,
    section_source: &dyn ReadAt,
    uses_aes_ctr: bool,
    metadata: NcaMainHeaderMetadataFfi,
    fs_metadata: NcaFsHeaderMetadata,
    decrypted_main_header: &[u8],
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    let verified = match verify_nca_section_and_open_pfs0_with_detail(
        fs_header,
        fs_info,
        entry.len(),
        section_source,
        uses_aes_ctr,
    ) {
        Ok(v) => v,
        Err((err, detail)) => {
            if let Some(int_err) = detail {
                LAST_NCA_OPEN_DIAG.with(|slot| {
                    let mut guard = slot.borrow_mut();
                    let entry = guard.get_or_insert_with(NcaOpenDiagnostic::default);
                    entry.integrity = Some(int_err);
                    entry.nca_proper_key_gen = metadata.proper_key_generation;
                });
            }
            return Err(NcaFilesystemOpenError::FileSystemHeader(err));
        }
    };

    if !entry.is_stable() || !section_source.is_stable() {
        return Err(NcaFilesystemOpenError::SourceChanged);
    }

    clear_last_nca_open_diagnostic();
    Ok(consume(&verified, metadata, fs_metadata, decrypted_main_header))
}

/// Resolve a common ticket key only when the authenticated ticket's exact
/// Rights ID equals the decrypted NCA header Rights ID.
pub(crate) fn resolve_authenticated_ticket_key(
    ticket: &AuthenticatedTicket<'_>,
    nca_rights_id: &[u8; 16],
    key_file_contents: &[u8],
) -> Result<crate::nca_crypto::SecretKey16, NcaFilesystemOpenError> {
    if ticket.rights_id() != nca_rights_id {
        return Err(NcaFilesystemOpenError::TicketRightsIdMismatch);
    }
    match ticket.title_key_type() {
        crate::ticket::TicketTitleKeyType::Aes128Cbc => {
            decrypt_common_ticket_title_key(ticket, key_file_contents)
                .map_err(NcaFilesystemOpenError::TicketKey)
        }
        crate::ticket::TicketTitleKeyType::Rsa2048 => {
            decrypt_personalized_ticket_title_key(ticket, key_file_contents)
                .map_err(NcaFilesystemOpenError::TicketKey)
        }
    }
}

/// Fast header-only opener for Program NCAs inside either PFS0/NSP or XCI/HFS0:
/// validates NCA AES-XTS header, production Sign1, FsHeader SHA-256, Rights-ID
/// key resolution (`title.keys` or embedded `.tik` + `prod.keys` `titlekek_XX`),
/// and the selected section's hierarchical integrity tree without hashing
/// multi-GB payloads.
pub(crate) fn with_authenticated_nca_filesystem_from_package_with_decrypted_header<R>(
    entry: &dyn ReadAt,
    package_for_ticket: Option<PackageTicketSource<'_, '_>>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    expected_content_type: Option<u8>,
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner_with_package(
        entry,
        package_for_ticket,
        prod_keys_contents,
        title_keys_contents,
        None,
        None,
        true,
        expected_content_type,
        filesystem_index,
        consume,
    )
}

/// Fast header-only opener for Program NCAs in PFS0 archives (wrapper around
/// `with_authenticated_nca_filesystem_from_package_with_decrypted_header`).
pub(crate) fn with_authenticated_nca_filesystem_from_source_with_decrypted_header<R>(
    entry: &dyn ReadAt,
    package_for_ticket: Option<&Pfs0Archive<'_>>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    expected_content_type: Option<u8>,
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_authenticated_nca_filesystem_from_package_with_decrypted_header(
        entry,
        package_for_ticket.map(PackageTicketSource::Pfs0),
        prod_keys_contents,
        title_keys_contents,
        expected_content_type,
        filesystem_index,
        consume,
    )
}

fn with_verified_nca_filesystem_inner<R>(
    entry: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    authenticated_ticket: Option<&AuthenticatedTicket<'_>>,
    ticket_key_file_contents: Option<&[u8]>,
    require_production_sign1: bool,
    expected_content_type: Option<u8>,
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner_with_package(
        entry,
        None,
        prod_keys_contents,
        title_keys_contents,
        authenticated_ticket,
        ticket_key_file_contents,
        require_production_sign1,
        expected_content_type,
        filesystem_index,
        consume,
    )
}

fn with_verified_nca_filesystem_inner_with_package<R>(
    entry: &dyn ReadAt,
    package_for_ticket: Option<PackageTicketSource<'_, '_>>,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    authenticated_ticket: Option<&AuthenticatedTicket<'_>>,
    ticket_key_file_contents: Option<&[u8]>,
    require_production_sign1: bool,
    expected_content_type: Option<u8>,
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    clear_last_nca_open_diagnostic();
    let decrypted = read_and_decrypt_nca_header(entry, prod_keys_contents)?;
    if let Some(expected) = expected_content_type {
        if decrypted.metadata.content_type != expected {
            return Err(NcaFilesystemOpenError::UnexpectedContentType {
                expected,
                actual: decrypted.metadata.content_type,
            });
        }
    }
    // Keep the opaque Sign1 capability alive for the full filesystem operation.
    // The capability borrows these exact decrypted main-header bytes.
    let _authenticated_sign1 = if require_production_sign1 {
        Some(
            crate::nca_header_signature::verify_production_nca_header_sign1(
                &decrypted.plaintext[..0x400],
            )
            .map_err(NcaFilesystemOpenError::HeaderSign1)?,
        )
    } else {
        None
    };
    let metadata = decrypted.metadata;

    let fs_info = *metadata
        .file_systems
        .get(filesystem_index)
        .ok_or(NcaFilesystemOpenError::FileSystemIndexOutOfRange)?;
    if fs_info.start_sector == 0 || fs_info.end_sector <= fs_info.start_sector {
        return Err(NcaFilesystemOpenError::FileSystemMissing);
    }

    let header_start = SECTION_HEADER_OFFSET
        .checked_add(
            filesystem_index
                .checked_mul(SECTION_HEADER_SIZE)
                .ok_or(NcaFilesystemOpenError::FileSystemIndexOutOfRange)?,
        )
        .ok_or(NcaFilesystemOpenError::FileSystemIndexOutOfRange)?;
    let header_end = header_start
        .checked_add(SECTION_HEADER_SIZE)
        .ok_or(NcaFilesystemOpenError::FileSystemIndexOutOfRange)?;
    let fs_header = decrypted
        .plaintext
        .get(header_start..header_end)
        .ok_or(NcaFilesystemOpenError::FileSystemIndexOutOfRange)?;

    let fs_metadata =
        parse_nca_fs_header(fs_header).map_err(NcaFilesystemOpenError::FileSystemHeader)?;
    fs_metadata
        .validate_contiguous_hashed_pfs0()
        .map_err(NcaFilesystemOpenError::FileSystemHeader)?;
    if fs_metadata.fs_type != NcaFsType::PartitionFs {
        return Err(NcaFilesystemOpenError::FileSystemHeader(
            NcaFsHeaderError::UnsupportedPfs0Layout,
        ));
    }

    let file_system_info = NcaFileSystemInfoFfi {
        start_sector: fs_info.start_sector,
        end_sector: fs_info.end_sector,
        hash_sectors: fs_info.hash_sectors,
        reserved: fs_info.reserved,
    };

    if authenticated_ticket.is_some() {
        if metadata.has_rights_id == 0 {
            return Err(NcaFilesystemOpenError::TicketRequiresRightsId);
        }
        if !matches!(fs_metadata.encryption_type, NcaEncryptionType::AesCtr) {
            return Err(NcaFilesystemOpenError::TicketRequiresAesCtr);
        }
    }

    match fs_metadata.encryption_type {
        NcaEncryptionType::None => {
            let section_source = PlainNcaSectionSource::new(entry, file_system_info)?;
            verify_and_consume(
                entry,
                fs_header,
                file_system_info,
                &section_source,
                false,
                metadata,
                fs_metadata,
                &decrypted.plaintext[..crate::nca_header_signature::NCA_MAIN_HEADER_SIZE],
                consume,
            )
        }
        NcaEncryptionType::AesCtr => {
            if metadata.has_rights_id != 0 && authenticated_ticket.is_none() {
                let resolved = resolve_package_title_key_candidates(
                    package_for_ticket,
                    &metadata.rights_id,
                    metadata.proper_key_generation,
                    prod_keys_contents,
                    title_keys_contents,
                )?;
                let mut attempted_sources = Vec::with_capacity(resolved.candidates.len());
                let mut last_err: Option<NcaFilesystemOpenError> = None;
                let mut last_int_fail: Option<NcaSectionIntegrityFailure> = None;

                for (candidate_key, label) in resolved.candidates {
                    attempted_sources.push(label);
                    let section_source = NcaCtrSectionSource::from_file_system(
                        entry,
                        &candidate_key,
                        &metadata,
                        fs_header,
                        filesystem_index,
                    )
                    .map_err(NcaFilesystemOpenError::CtrReader)?;
                    match verify_nca_section_and_open_pfs0_with_detail(
                        fs_header,
                        file_system_info,
                        entry.len(),
                        &section_source,
                        true,
                    ) {
                        Ok(verified) => {
                            if !entry.is_stable() || !section_source.is_stable() {
                                return Err(NcaFilesystemOpenError::SourceChanged);
                            }
                            clear_last_nca_open_diagnostic();
                            return Ok(consume(
                                &verified,
                                metadata,
                                fs_metadata,
                                &decrypted.plaintext
                                    [..crate::nca_header_signature::NCA_MAIN_HEADER_SIZE],
                            ));
                        }
                        Err((err, detail)) => {
                            last_int_fail = detail;
                            last_err = Some(NcaFilesystemOpenError::FileSystemHeader(err));
                            let retryable = matches!(
                                detail.map(|d| d.error),
                                Some(ERROR_MASTER_HASH_MISMATCH) | Some(ERROR_DATA_HASH_MISMATCH)
                            );
                            if !retryable {
                                break;
                            }
                        }
                    }
                }

                LAST_NCA_OPEN_DIAG.with(|slot| {
                    *slot.borrow_mut() = Some(NcaOpenDiagnostic {
                        integrity: last_int_fail,
                        nca_proper_key_gen: metadata.proper_key_generation,
                        ticket_common_key_id: resolved.ticket_common_key_id,
                        title_keys_status: resolved.title_keys_status,
                        attempted_sources,
                    });
                });
                return Err(last_err.unwrap_or(NcaFilesystemOpenError::RightsIdRequiresTitleKey));
            }

            let section_key = if metadata.has_rights_id != 0 {
                let ticket = authenticated_ticket.expect("checked above");
                let key_file = ticket_key_file_contents
                    .ok_or(NcaFilesystemOpenError::RightsIdRequiresTitleKey)?;
                resolve_authenticated_ticket_key(ticket, &metadata.rights_id, key_file)?
            } else {
                // Atmosphère spl::smc::GenerateAesKek maps user_generation ->
                // max(user_generation - 1, pkg1::KeyGeneration_1_0_0), so NCA
                // proper_key_generation 8 selects key_area_key_application_07.
                let key_area_key_slot = metadata.proper_key_generation.saturating_sub(1);
                let key_area_access_key = parse_key_area_access_key_safe(
                    prod_keys_contents,
                    metadata.key_index,
                    key_area_key_slot,
                )
                .map_err(NcaFilesystemOpenError::KeyAreaAccessKeyParse)?;

                let encrypted_key_area = decrypted
                    .plaintext
                    .get(0x300..0x400)
                    .ok_or(NcaFilesystemOpenError::SectionRangeInvalid)?;
                decrypt_aes_ctr_key(encrypted_key_area, key_area_access_key.as_bytes())
                    .map_err(NcaFilesystemOpenError::KeyAreaUnwrap)?
            };

            let section_source = NcaCtrSectionSource::from_file_system(
                entry,
                &section_key,
                &metadata,
                fs_header,
                filesystem_index,
            )
            .map_err(NcaFilesystemOpenError::CtrReader)?;

            verify_and_consume(
                entry,
                fs_header,
                file_system_info,
                &section_source,
                true,
                metadata,
                fs_metadata,
                &decrypted.plaintext[..crate::nca_header_signature::NCA_MAIN_HEADER_SIZE],
                consume,
            )
        }
        other => Err(NcaFilesystemOpenError::UnsupportedEncryption(other as u8)),
    }
}

/// Opens an unencrypted or rights-free AES-CTR NCA filesystem. Rights-ID
/// protected content remains rejected by this API; use the explicit title-key
/// API below when the caller supplies a matching user-owned title.keys mapping.
pub fn with_verified_nca_filesystem<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        None,
        None,
        None,
        false,
        None,
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

/// Opens a rights-ID protected NCA filesystem with an explicit user-supplied
/// title.keys mapping. The exact NCA Rights ID must have one unique mapping.
/// Ticket parsing/signature verification and titlekek derivation are separate
/// and are not implied by accepting this externally supplied key.
pub fn with_verified_nca_filesystem_with_title_keys<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    title_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        Some(title_keys_contents),
        None,
        None,
        false,
        None,
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

/// Opens a filesystem only after production NCA header Sign1, structural
/// header parsing, and section Hierarchical-SHA256 integrity checks pass.
/// This is the fail-closed choice for title loading. It does not authenticate
/// Sign2, CNMT/tickets or title-key provenance.
pub fn with_authenticated_nca_filesystem<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        None,
        None,
        None,
        true,
        None,
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

/// Rights-ID variant of the production-Sign1-authenticated filesystem API.
/// The title key remains explicitly user-supplied; this does not authenticate
/// ticket signatures or derive titlekeks.
pub fn with_authenticated_nca_filesystem_with_title_keys<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    title_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        Some(title_keys_contents),
        None,
        None,
        true,
        None,
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

/// Production-Sign1 filesystem opener which also lends the exact
/// decrypted 0x400-byte main header to the callback. The bytes remain borrowed
/// only for the scoped callback and must not be retained.
pub fn with_authenticated_nca_filesystem_with_decrypted_header<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        None,
        None,
        None,
        true,
        None,
        filesystem_index,
        consume,
    )
}

/// Rights-ID production-Sign1 variant which lends the exact decrypted main
/// header to the callback for subsequent ACID-bound NCA Sign2 verification.
pub fn with_authenticated_nca_filesystem_with_title_keys_and_decrypted_header<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    title_keys_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
        &[u8],
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        Some(title_keys_contents),
        None,
        None,
        true,
        None,
        filesystem_index,
        consume,
    )
}

/// Opens a production-Sign1-authenticated NCA filesystem using an
/// authenticated common-mode ES ticket as its Rights-ID content key.
///
/// The caller-owned key file supplies the PKI root modulus and ticket
/// common-key/titlekek material. The ticket is validated through the supplied
/// concatenated certificate chain before the NCA header is decrypted. Its
/// Rights ID is then compared byte-for-byte with the NCA header Rights ID
/// before any title-key decryption is used for section AES-CTR.
///
/// Personalized RSA2048 tickets remain unsupported by the current ticket-key
/// resolver. The existing explicit `title.keys` API remains available.
pub fn with_authenticated_nca_filesystem_with_ticket<R>(
    entry: &CnmtHashMatchedNcaEntry<'_>,
    prod_keys_contents: &[u8],
    certificate_chain_contents: &[u8],
    ticket_contents: &[u8],
    filesystem_index: usize,
    consume: impl FnOnce(
        &NcaVerifiedDataSource<'_>,
        NcaMainHeaderMetadataFfi,
        NcaFsHeaderMetadata,
    ) -> R,
) -> Result<R, NcaFilesystemOpenError> {
    let root = parse_pki_root_modulus(prod_keys_contents)
        .map_err(NcaFilesystemOpenError::TicketRootKey)?;
    let certificate_chain = parse_certificate_chain(certificate_chain_contents)
        .map_err(NcaFilesystemOpenError::TicketCertificateChain)?;
    let parsed_ticket = parse_ticket(ticket_contents)
        .map_err(NcaFilesystemOpenError::TicketParse)?;
    let authenticated_ticket = authenticate_ticket(parsed_ticket, &certificate_chain, &root)
        .map_err(NcaFilesystemOpenError::TicketAuthentication)?;

    with_verified_nca_filesystem_inner(
        entry,
        prod_keys_contents,
        None,
        Some(&authenticated_ticket),
        Some(prod_keys_contents),
        true,
        None,
        filesystem_index,
        move |verified, metadata, fs_metadata, _decrypted_main_header| {
            consume(verified, metadata, fs_metadata)
        },
    )
}

pub fn abi_self_check() -> bool {
    NCA_HEADER_REGION_SIZE == 0xC00
        && SECTION_HEADER_OFFSET == 0x400
        && SECTION_HEADER_SIZE == 0x200
        && HEADER_KEY_BYTES == 32
        && KEY_AREA_KEY_BYTES == 16
        && ENCRYPTION_NONE == 1
        && ENCRYPTION_AES_CTR == 3
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cnmt::CnmtContentRecordFfi,
        cnmt_catalog::reconcile_verified_cnmt_with_pfs0,
        cnmt_title_loader::VerifiedCnmt,
        nca_crypto::encrypt_nca2_header_for_test,
        package::{pfs0::Pfs0Archive, SliceSource},
    };
    use aes::{cipher::{Array, BlockCipherEncrypt, KeyInit}, Aes128};
    use crate::{
        sha256,
    };

    const SECTION_OFFSET: usize = 0xC00;
    const SECTION_SIZE: usize = 0x5000;
    const SECTION_END_SECTOR: u32 = ((SECTION_OFFSET + SECTION_SIZE) / 0x200) as u32;
    const DATA_REGION_OFFSET: usize = 0x1000;
    const DATA_REGION_SIZE: usize = 0x805;
    const HASH_REGION_OFFSET: usize = 0x200;
    const HASH_BLOCK_SIZE: usize = 0x400;
    const CONTENT_ID: [u8; 16] = [
        0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
        0x59, 0x5a, 0x5b, 0x5c, 0x5d, 0x5e, 0x5f, 0x60,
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

    fn make_pfs0_data() -> Vec<u8> {
        let name = b"fixture.nacp";
        let payload = b"metadata";
        let mut data = vec![0u8; DATA_REGION_SIZE];
        data[..4].copy_from_slice(b"PFS0");
        put32(&mut data, 4, 1);
        put32(&mut data, 8, (name.len() + 1) as u32);
        put64(&mut data, 0x10, 0);
        put64(&mut data, 0x18, payload.len() as u64);
        put32(&mut data, 0x20, 0);

        let strings_offset = 0x10 + 0x18;
        data[strings_offset..strings_offset + name.len()].copy_from_slice(name);
        data[strings_offset + name.len()] = 0;
        let payload_offset = strings_offset + name.len() + 1;
        data[payload_offset..payload_offset + payload.len()].copy_from_slice(payload);
        data
    }

    fn make_nca(encryption: u8, rights_id: bool) -> (Vec<u8>, [u8; 32]) {
        let upper_iv = 0x1122_3344_5566_7788u64;
        let mut fs_header = [0u8; SECTION_HEADER_SIZE];
        if encryption == ENCRYPTION_AES_CTR {
            put64(&mut fs_header, 0x140, upper_iv);
        }
        put16(&mut fs_header, 0, 2);
        fs_header[2] = 1;
        fs_header[3] = 2;
        fs_header[4] = encryption;
        fs_header[5] = 0;
        put32(&mut fs_header, 0x28, HASH_BLOCK_SIZE as u32);
        put32(&mut fs_header, 0x2c, 2);
        put64(&mut fs_header, 0x30, HASH_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x38, 0x60);
        put64(&mut fs_header, 0x40, DATA_REGION_OFFSET as u64);
        put64(&mut fs_header, 0x48, DATA_REGION_SIZE as u64);

        let data_region = make_pfs0_data();
        let mut section = vec![0u8; SECTION_SIZE];
        section[DATA_REGION_OFFSET..DATA_REGION_OFFSET + DATA_REGION_SIZE]
            .copy_from_slice(&data_region);

        for (block_index, offset) in (0..DATA_REGION_SIZE).step_by(HASH_BLOCK_SIZE).enumerate() {
            let amount = core::cmp::min(HASH_BLOCK_SIZE, DATA_REGION_SIZE - offset);
            let digest = sha256::digest(&data_region[offset..offset + amount]);
            let hash_start = HASH_REGION_OFFSET + block_index * 32;
            section[hash_start..hash_start + 32].copy_from_slice(&digest);
        }
        let master_hash = sha256::digest(&section[HASH_REGION_OFFSET..HASH_REGION_OFFSET + 0x60]);
        fs_header[0x08..0x28].copy_from_slice(&master_hash);

        let nca_size = SECTION_OFFSET + SECTION_SIZE;
        let mut plaintext_header = [0u8; NCA_HEADER_REGION_SIZE];
        plaintext_header[0x200..0x204].copy_from_slice(b"NCA2");
        plaintext_header[0x204] = 0;
        plaintext_header[0x205] = 0;
        plaintext_header[0x206] = 3;
        plaintext_header[0x207] = 0;
        put64(&mut plaintext_header, 0x208, nca_size as u64);
        put64(&mut plaintext_header, 0x210, 0x0100_0000_0000_1000);
        if rights_id {
            plaintext_header[0x230..0x240].copy_from_slice(&[0x11; 16]);
        }
        if encryption == ENCRYPTION_AES_CTR {
            let access_key: [u8; 16] = core::array::from_fn(|index| index as u8);
            let section_key: [u8; 16] = core::array::from_fn(|index| 0xa0 + index as u8);
            let access_key_array = Array::from(access_key);
            let cipher = Aes128::new(&access_key_array);
            let mut encrypted_section_key = Array::from(section_key);
            cipher.encrypt_block(&mut encrypted_section_key);
            plaintext_header[0x320..0x330].copy_from_slice(&encrypted_section_key);
            crate::nca_crypto::decrypt_aes_ctr_at_offset(
                &mut section,
                &section_key,
                upper_iv,
                SECTION_OFFSET as u64,
            )
            .unwrap();
        }
        put32(&mut plaintext_header, 0x240, 6);
        put32(&mut plaintext_header, 0x244, SECTION_END_SECTOR);
        plaintext_header[0x400..0x600].copy_from_slice(&fs_header);
        let fs_hash = sha256::digest(&plaintext_header[0x400..0x600]);
        plaintext_header[0x280..0x2a0].copy_from_slice(&fs_hash);

        let header_key: [u8; 32] = core::array::from_fn(|index| index as u8);
        let encrypted_header = encrypt_nca2_header_for_test(&plaintext_header, &header_key);
        let mut nca = vec![0u8; nca_size];
        nca[..NCA_HEADER_REGION_SIZE].copy_from_slice(&encrypted_header);
        nca[SECTION_OFFSET..SECTION_OFFSET + SECTION_SIZE].copy_from_slice(&section);
        (nca, header_key)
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

    fn make_matched_entry<'source>(
        package: &Pfs0Archive<'source>,
        nca: &[u8],
    ) -> CnmtHashMatchedNcaEntry<'source> {
        let record = CnmtContentRecordFfi {
            hash: sha256::digest(nca),
            content_id: CONTENT_ID,
            size: nca.len() as u64,
            ..CnmtContentRecordFfi::default()
        };
        let cnmt = VerifiedCnmt::from_parts_for_tests(
            crate::cnmt::CnmtSummaryFfi {
                content_count: 1,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..crate::cnmt::CnmtSummaryFfi::default()
            },
            vec![record],
            Vec::new(),
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(package, &cnmt).unwrap();
        catalog
            .verify_nca_content_hash(package, &CONTENT_ID, 64 * 1024)
            .unwrap()
    }

    fn prod_keys(header_key: &[u8; 32], include_key_area: bool) -> String {
        let mut output = String::from("header_key = ");
        for byte in header_key {
            output.push_str(&format!("{byte:02x}"));
        }
        output.push('\n');
        if include_key_area {
            // make_nca sets key_generation_2 = 3 -> pkg1 key slot 02.
            output.push_str("key_area_key_application_02 = 000102030405060708090a0b0c0d0e0f\n");
        }
        output
    }

    fn title_keys(title_key: [u8; 16]) -> String {
        let mut output = String::from("11111111111111111111111111111111 = ");
        for byte in title_key {
            output.push_str(&format!("{byte:02x}"));
        }
        output.push('\n');
        output
    }

    const FIXTURE_TITLE_KEY: [u8; 16] = [
        0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
        0xa8, 0xa9, 0xaa, 0xab, 0xac, 0xad, 0xae, 0xaf,
    ];


    #[test]
    fn opens_plaintext_nca_section_only_after_cnmt_and_integrity_checks() {
        let (nca, header_key) = make_nca(ENCRYPTION_NONE, false);
        let keys = prod_keys(&header_key, false);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        let (file_count, (program_id, data_size)) = with_verified_nca_filesystem(
            &matched,
            keys.as_bytes(),
            0,
            |verified, header, fs| {
                let inner = Pfs0Archive::parse(verified).unwrap();
                (inner.entries().len(), (header.program_id, fs.data_region.size))
            },
        )
        .unwrap();

        assert_eq!(file_count, 1);
        assert_eq!(program_id, 0x0100_0000_0000_1000);
        assert_eq!(data_size, DATA_REGION_SIZE as u64);
    }

    #[test]
    fn production_sign1_gate_rejects_unsigned_nca_before_callback() {
        let (nca, header_key) = make_nca(ENCRYPTION_NONE, false);
        let keys = prod_keys(&header_key, false);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);
        let mut callback_called = false;

        let result = with_authenticated_nca_filesystem(
            &matched,
            keys.as_bytes(),
            0,
            |_, _, _| {
                callback_called = true;
            },
        );

        assert_eq!(
            result,
            Err(NcaFilesystemOpenError::HeaderSign1(
                crate::nca_header_signature::NcaHeaderSign1Error::SignatureMismatch
            ))
        );
        assert!(!callback_called);
    }

    #[test]
    fn inspects_unmatched_package_nca_header_for_candidate_filtering() {
        let (nca, header_key) = make_nca(ENCRYPTION_NONE, false);
        let source = SliceSource::new(&nca);
        let keys = prod_keys(&header_key, false);

        // The header is structurally readable, but this is a Program NCA
        // fixture and the returned type hint is not an authentication claim.
        assert_eq!(inspect_nca_content_type(&source, keys.as_bytes()).unwrap(), 0);
    }

    #[test]
    fn metadata_nca_opener_rejects_non_meta_content_before_sign1_work() {
        let (nca, header_key) = make_nca(ENCRYPTION_NONE, false);
        let source = SliceSource::new(&nca);
        let keys = prod_keys(&header_key, false);

        let result = with_authenticated_metadata_nca_filesystem_from_package_entry(
            &source,
            keys.as_bytes(),
            None,
            0,
            |_, _, _| (),
        );

        assert_eq!(
            result,
            Err(NcaFilesystemOpenError::UnexpectedContentType {
                expected: NCA_CONTENT_TYPE_META,
                actual: 0,
            })
        );
    }

    #[test]
    fn opens_rights_free_aes_ctr_nca_and_verifies_decrypted_pfs0() {
        let (nca, header_key) = make_nca(ENCRYPTION_AES_CTR, false);
        let keys = prod_keys(&header_key, true);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        let contents = with_verified_nca_filesystem(
            &matched,
            keys.as_bytes(),
            0,
            |verified, _, _| {
                let inner = Pfs0Archive::parse(verified).unwrap();
                let entry = inner.entry_source("fixture.nacp").unwrap();
                let mut bytes = [0u8; 8];
                entry.read_at(0, &mut bytes).unwrap();
                bytes
            },
        )
        .unwrap();

        assert_eq!(&contents, b"metadata");
    }

    #[test]
    fn legacy_nca_api_still_rejects_rights_id_content_without_explicit_title_keys() {
        let (nca, header_key) = make_nca(ENCRYPTION_AES_CTR, true);
        let keys = prod_keys(&header_key, true);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        assert_eq!(
            with_verified_nca_filesystem(&matched, keys.as_bytes(), 0, |_, _, _| ()),
            Err(NcaFilesystemOpenError::RightsIdRequiresTitleKey)
        );
    }

    #[test]
    fn opens_rights_id_aes_ctr_content_with_exact_user_title_key_mapping() {
        let (nca, header_key) = make_nca(ENCRYPTION_AES_CTR, true);
        let keys = prod_keys(&header_key, false);
        let supplied_title_keys = title_keys(FIXTURE_TITLE_KEY);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        let contents = with_verified_nca_filesystem_with_title_keys(
            &matched,
            keys.as_bytes(),
            supplied_title_keys.as_bytes(),
            0,
            |verified, header, _| {
                assert_eq!(header.rights_id, [0x11; 16]);
                let inner = Pfs0Archive::parse(verified).unwrap();
                let entry = inner.entry_source("fixture.nacp").unwrap();
                let mut bytes = [0u8; 8];
                entry.read_at(0, &mut bytes).unwrap();
                bytes
            },
        )
        .unwrap();

        assert_eq!(&contents, b"metadata");
    }

    #[test]
    fn rejects_wrong_title_key_at_nca_section_integrity_gate() {
        let (nca, header_key) = make_nca(ENCRYPTION_AES_CTR, true);
        let keys = prod_keys(&header_key, false);
        let wrong_title_key = title_keys([0x55; 16]);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        assert_eq!(
            with_verified_nca_filesystem_with_title_keys(
                &matched,
                keys.as_bytes(),
                wrong_title_key.as_bytes(),
                0,
                |_, _, _| (),
            ),
            Err(NcaFilesystemOpenError::FileSystemHeader(
                NcaFsHeaderError::IntegrityNotVerified
            ))
        );
    }

    #[test]
    fn rejects_missing_rights_id_title_key_mapping() {
        let (nca, header_key) = make_nca(ENCRYPTION_AES_CTR, true);
        let keys = prod_keys(&header_key, false);
        let supplied_title_keys = b"00112233445566778899aabbccddeeff = 000102030405060708090a0b0c0d0e0f";
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        assert_eq!(
            with_verified_nca_filesystem_with_title_keys(
                &matched,
                keys.as_bytes(),
                supplied_title_keys,
                0,
                |_, _, _| (),
            ),
            Err(NcaFilesystemOpenError::TitleKeyLookup(
                TitleKeyLookupError::Missing
            ))
        );
    }

    #[test]
    fn missing_filesystem_index_is_rejected() {
        let (nca, header_key) = make_nca(ENCRYPTION_NONE, false);
        let keys = prod_keys(&header_key, false);
        let package_bytes = make_outer_package(&nca);
        let package_source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&package_source).unwrap();
        let matched = make_matched_entry(&package, &nca);

        assert_eq!(
            with_verified_nca_filesystem(&matched, keys.as_bytes(), 4, |_, _, _| ()),
            Err(NcaFilesystemOpenError::FileSystemIndexOutOfRange)
        );
    }
}
