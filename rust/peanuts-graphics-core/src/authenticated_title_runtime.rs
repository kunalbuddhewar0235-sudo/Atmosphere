//! Authenticated, process-owned title execution orchestration.
//!
//! One Rust launch-session boundary for a program whose CNMT has already been
//! loaded from an integrity-verified metadata NCA. The constructor reconciles
//! the complete outer PFS0 catalog, verifies the selected Program NCA content
//! hash, authenticates NCA Sign1 / NPDM ACID / NCA Sign2, maps the NSO and
//! supported MOD0 relative relocations, creates the owned process stack, and
//! publishes the authenticated main thread.
//!
//! This API deliberately does not accept raw CNMT structs, raw NPDM, or
//! arbitrary NSO bytes. Those values cannot bypass typed verification gates.

use crate::cnmt_catalog::{
    reconcile_verified_cnmt_with_pfs0, CatalogValidationError, NcaContentHashError,
    VerifiedPackageCatalog,
};
use crate::cnmt_content_resolver::{
    resolve_verified_content_set, ContentSetResolutionError, ResolvedTitleContentSet,
};
use crate::cnmt_title_loader::VerifiedCnmt;
use crate::guest_memory::{GuestMemory, MemoryError, PAGE_SIZE};
use crate::guest_memory_budget::MAXIMUM_GUEST_MEMORY_BUDGET_BYTES;
use crate::guest_memory_pools::{
    GuestMemoryPoolError, GuestMemoryPoolPlan, GuestMemoryPoolSnapshot, GuestMemoryPools,
    PoolBuffer, PoolReservation, APPLET_GAMEPLAY_DEFAULT_BYTES,
};
use crate::guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryObjectIdentity};
use crate::maxwell_shader_execution_context::{
    MaxwellShaderExecutionContext, MaxwellShaderExecutionContextInput,
};
use crate::maxwell_gm20b_graphics::{
    compose_gm20b_vertex_a_b_program, Gm20bVertexCompositionError,
};
use crate::maxwell_command_processor::{
    MaxwellCommandBatch, MaxwellCommandProcessorState, MaxwellDrawEvent,
};
use crate::maxwell_vulkan_draw_description::{
    build_maxwell_vulkan_draw_description, MaxwellVulkanDrawDescription,
    MaxwellVulkanDrawDescriptionError,
};
use crate::maxwell_vulkan_graphics_pipeline::{
    align_up_u64, build_vulkan_draw_command_plan, stage_draw_buffers, GraphicsDeviceLimits,
    StagedGraphicsDraw, StagedGraphicsDrawBatch, VulkanGraphicsPlanError,
    CompiledGuestGraphicsShaderPair, Gm20bShaderCompileError,
    DRAW_STAGING_ALIGNMENT_BYTES, MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
use crate::maxwell_guest_shader_program::{
    read_guest_maxwell_shader_program, read_guest_maxwell_shader_program_to_exit,
    GuestMaxwellShaderImageError, GuestMaxwellShaderProgramImage,
};
use crate::nvhost_syncpoint::NvHostFence;
use crate::parallel_runtime_contracts::ResourceAccess;
use crate::guest_process::GuestProcessState;
use crate::hid_input::HidInputSnapshot;
use crate::guest_process_coordinator::{
    GuestProcessCoordinatorError, GuestProcessSessionCoordinator, GuestThreadResourceSnapshot,
};
use crate::guest_process_manager::GuestProcessToken;
use crate::guest_scheduler::GuestSchedulerStep;
use crate::guest_thread_create::{
    AuthenticatedGuestThreadCreatePolicy, AuthenticatedGuestThreadPolicyError,
    GuestThreadEntropySource,
};
use crate::horizon_svc::{register_core_guest_svc_handlers, GuestSvcDispatcher};
use crate::horizon_physical_memory::HorizonPhysicalMemory;
use crate::metadata_nca_loader::{
    discover_verified_cnmt_from_pfs0_package, discover_verified_cnmt_from_xci_package,
    MetadataNcaDiscoveryError,
};
use crate::nca_filesystem::{
    inspect_authenticated_nca_filesystem_header, read_authenticated_nca_romfs_file,
    read_authenticated_nca_romfs_directory, read_authenticated_nca_romfs_entry_type,
    with_authenticated_nca_filesystem_auto,
    with_authenticated_nca_filesystem_auto_with_title_keys,
    open_authenticated_nca_romfs_backing, AuthenticatedNcaRomFsBacking,
    NcaFilesystemOpenError,
};
use crate::romfs::{RomFsArchive, RomFsDirectoryEntry, RomFsEntryType, RomFsError};
use crate::nvdrv::{NvDrvDevice, NvDrvError, NvDrvReply, MAX_NVHOST_GPFIFO_INLINE_BYTES};
use crate::package::{
    pfs0::{Pfs0Archive, Pfs0Error},
    xci_package_source::{XciSecurePackageSource, XciSecurePackageSourceError},
    FileSource, ReadAt,
};
use crate::title_program_loader::LoadedAuthenticatedProgramNso;

/// Default logical guest-memory ceiling for Switch titles. This is a sparse
/// address-space/backing limit, not an eager 4 GiB allocation; committed pages
/// remain bounded by the runtime memory budget and Android host headroom.
pub const DEFAULT_GUEST_MEMORY_BUDGET_BYTES: u64 = MAXIMUM_GUEST_MEMORY_BUDGET_BYTES;
pub const DEFAULT_PROGRAM_MODULE_BASE: u64 = 0x0800_0000;
pub const DEFAULT_MAIN_STACK_BASE: u64 = 0x6000_0000;
pub const DEFAULT_MAIN_STACK_SIZE: usize = 1024 * 1024;
pub const DEFAULT_NPDM_ENTRY_NAME: &str = "main.npdm";
pub const DEFAULT_NSO_ENTRY_NAME: &str = "main";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticatedTitleRuntimeError {
    InvalidConfiguration,
    Memory(MemoryError),
    MemoryPools(GuestMemoryPoolError),
    Catalog(CatalogValidationError),
    MetadataNcaDiscovery(MetadataNcaDiscoveryError),
    ContentSetResolution(ContentSetResolutionError),
    NcaContentHash(NcaContentHashError),
    NcaFilesystem(NcaFilesystemOpenError),
    NcaContentTypeMismatch { expected: u8, actual: u8 },
    Pfs0(Pfs0Error),
    XciPackageSource(XciSecurePackageSourceError),
    UnsupportedPackageFormat,
    Process(GuestProcessCoordinatorError),
    ThreadPolicy(AuthenticatedGuestThreadPolicyError),
    NvDrv(NvDrvError),
    ServiceRegistrationFailed,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingDrawStageError {
    Runtime(AuthenticatedTitleRuntimeError),
    DrawDescription(MaxwellVulkanDrawDescriptionError<AuthenticatedTitleRuntimeError>),
    Plan(VulkanGraphicsPlanError),
    GuestShaderImage(GuestMaxwellShaderImageError<AuthenticatedTitleRuntimeError>),
    GuestShaderTranslation(Gm20bShaderCompileError),
    GuestVertexProgramComposition(Gm20bVertexCompositionError),
    GuestShaderStageConfiguration,
    UnsupportedGuestShaderResources,
    AllocationFailure,
}

/// Validated, staged Maxwell draw batch paired with the `nvdrv` submission IDs
/// that must NOT advance their syncpoints until Vulkan finishes executing it.
#[derive(Clone, Debug)]
pub struct PendingGpuDrawBatch {
    pub batch: StagedGraphicsDrawBatch,
    pub submission_ids: Vec<u64>,
}

impl From<MemoryError> for AuthenticatedTitleRuntimeError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
}
impl From<GuestMemoryPoolError> for AuthenticatedTitleRuntimeError {
    fn from(value: GuestMemoryPoolError) -> Self { Self::MemoryPools(value) }
}
impl From<CatalogValidationError> for AuthenticatedTitleRuntimeError {
    fn from(value: CatalogValidationError) -> Self { Self::Catalog(value) }
}
impl From<GuestProcessCoordinatorError> for AuthenticatedTitleRuntimeError {
    fn from(value: GuestProcessCoordinatorError) -> Self { Self::Process(value) }
}
impl From<AuthenticatedGuestThreadPolicyError> for AuthenticatedTitleRuntimeError {
    fn from(value: AuthenticatedGuestThreadPolicyError) -> Self { Self::ThreadPolicy(value) }
}
impl From<NvDrvError> for AuthenticatedTitleRuntimeError {
    fn from(value: NvDrvError) -> Self { Self::NvDrv(value) }
}

/// Explicit guest address-space and title-selection parameters. The loader
/// validates every mapping against GuestMemory's budget and overlap rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedTitleRuntimeConfig {
    pub guest_memory_budget_bytes: u64,
    pub program_id_offset: u8,
    pub filesystem_index: usize,
    pub npdm_entry_name: String,
    pub nso_entry_name: String,
    pub module_base: u64,
    pub main_stack_base: u64,
    pub main_stack_size: usize,
}

impl Default for AuthenticatedTitleRuntimeConfig {
    fn default() -> Self {
        Self {
            guest_memory_budget_bytes: DEFAULT_GUEST_MEMORY_BUDGET_BYTES,
            program_id_offset: 0,
            filesystem_index: 0,
            npdm_entry_name: DEFAULT_NPDM_ENTRY_NAME.to_owned(),
            nso_entry_name: DEFAULT_NSO_ENTRY_NAME.to_owned(),
            module_base: DEFAULT_PROGRAM_MODULE_BASE,
            main_stack_base: DEFAULT_MAIN_STACK_BASE,
            main_stack_size: DEFAULT_MAIN_STACK_SIZE,
        }
    }
}

impl AuthenticatedTitleRuntimeConfig {
    fn validate(&self) -> Result<(), AuthenticatedTitleRuntimeError> {
        let stack_size = u64::try_from(self.main_stack_size)
            .map_err(|_| AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        let stack_top = self.main_stack_base.checked_add(stack_size)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        if self.guest_memory_budget_bytes == 0
            || self.guest_memory_budget_bytes > MAXIMUM_GUEST_MEMORY_BUDGET_BYTES
            || self.npdm_entry_name.is_empty()
            || self.nso_entry_name.is_empty()
            || self.module_base % PAGE_SIZE as u64 != 0
            || self.main_stack_base % PAGE_SIZE as u64 != 0
            || self.main_stack_size < PAGE_SIZE
            || self.main_stack_size % PAGE_SIZE != 0
            || stack_top & 0xF != 0
        {
            return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
struct GuestGraphicsShaderStageCacheKey {
    slot: u8,
    memory_handle: u32,
    generation: u64,
    offset: u64,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
struct GuestGraphicsShaderCacheKey {
    vertex_a: Option<GuestGraphicsShaderStageCacheKey>,
    vertex_b: Option<GuestGraphicsShaderStageCacheKey>,
    fragment: GuestGraphicsShaderStageCacheKey,
}

const MAX_GUEST_GRAPHICS_SHADER_CACHE_ENTRIES: usize = 64;

/// Authenticate the unique metadata NCA from either an NSP/PFS0 package
/// or an XCI secure partition. The returned CNMT has passed NCA Sign1,
/// section-integrity and its own trailing digest checks.
fn discover_verified_cnmt_from_package_source(
    source: &dyn ReadAt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<VerifiedCnmt, AuthenticatedTitleRuntimeError> {
    if !source.is_stable() || source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        return discover_verified_cnmt_from_pfs0_package(
            source, prod_keys_contents, title_keys_contents, filesystem_index,
        ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery);
    }
    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    if source_len >= XCI_CARD_MAGIC_OFFSET + 4 {
        let mut card_magic = [0u8; 4];
        source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
            .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
        if &card_magic == b"HEAD" {
            return discover_verified_cnmt_from_xci_package(
                source, prod_keys_contents, title_keys_contents, filesystem_index,
            ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery);
        }
    }
    Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)
}

/// Reconcile all CNMT rows against the package index. When verify_hashes is
/// true, stream every NCA in the package against its CNMT SHA-256 record.
/// Reconcile the complete CNMT content catalog. When requested, also stream
/// every content NCA against its CNMT SHA-256, authenticate its NCA header
/// Sign1, decrypt its metadata with user-supplied keys when required, and
/// verify the selected filesystem's hierarchical integrity tree.
fn validate_content_package_catalog(
    source: &dyn ReadAt,
    cnmt: &VerifiedCnmt,
    verify_filesystems: bool,
    allow_bktr_update_metadata: bool,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<(), AuthenticatedTitleRuntimeError> {
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
        return validate_pfs0_catalog(
            &package, cnmt, verify_filesystems, allow_bktr_update_metadata,
            prod_keys_contents, title_keys_contents, filesystem_index,
        );
    }
    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    let mut card_magic = [0u8; 4];
    source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &card_magic != b"HEAD" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let secure_source = XciSecurePackageSource::new(source)
        .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
    let package = Pfs0Archive::parse(&secure_source)
        .map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    validate_pfs0_catalog(
        &package, cnmt, verify_filesystems, allow_bktr_update_metadata,
        prod_keys_contents, title_keys_contents, filesystem_index,
    )
}

fn validate_pfs0_catalog(
    package: &Pfs0Archive<'_>,
    cnmt: &VerifiedCnmt,
    verify_filesystems: bool,
    allow_bktr_update_metadata: bool,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<(), AuthenticatedTitleRuntimeError> {
    let catalog = reconcile_verified_cnmt_with_pfs0(package, cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    if verify_filesystems {
        for record in cnmt.content_records() {
            let matched = catalog.verify_nca_content_hash_default(package, &record.content_id)
                .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
            let authenticated_filesystem = match title_keys_contents {
                Some(title_keys) => with_authenticated_nca_filesystem_auto_with_title_keys(
                    &matched, prod_keys_contents, title_keys, filesystem_index,
                    |_verified_data, metadata, filesystem| (metadata.content_type, filesystem),
                ),
                None => with_authenticated_nca_filesystem_auto(
                    &matched, prod_keys_contents, filesystem_index,
                    |_verified_data, metadata, filesystem| (metadata.content_type, filesystem),
                ),
            };
            let (actual_content_type, filesystem_metadata) = match authenticated_filesystem {
                Ok(value) => value,
                Err(NcaFilesystemOpenError::FileSystemHeader(
                    crate::nca_fs_header::NcaFsHeaderError::UnsupportedStorageTransform,
                )) if allow_bktr_update_metadata => {
                    // The complete NCA already matched the authenticated CNMT
                    // content hash. Accept only its signed BKTR RomFS metadata;
                    // never treat its relocated section as a flat IVFC mount.
                    let (metadata, filesystem) = inspect_authenticated_nca_filesystem_header(
                        &matched, prod_keys_contents, filesystem_index,
                    ).map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)?;
                    if !filesystem.has_patch_layer
                        || filesystem.fs_type != crate::nca_fs_header::NcaFsType::RomFs
                        || filesystem.hash_type != crate::nca_fs_header::NcaHashType::HierarchicalIntegrity
                    {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::FileSystemHeader(
                                crate::nca_fs_header::NcaFsHeaderError::UnsupportedStorageTransform,
                            ),
                        ));
                    }
                    (metadata.content_type, filesystem)
                }
                Err(error) => return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(error)),
            };
            if record.content_type == crate::cnmt::CNMT_CONTENT_TYPE_DELTA_FRAGMENT
                && allow_bktr_update_metadata
            {
                // DeltaFragment rows are authenticated by the complete CNMT
                // hash and NCA header Sign1, but are not standalone filesystems
                // that this runtime mounts. Do not compare their independent
                // CNMT enum value to an NCA header enum value.
                let _ = actual_content_type;
                let _ = filesystem_metadata;
                continue;
            }
            if !crate::cnmt::nca_content_type_matches_cnmt(
                record.content_type,
                actual_content_type,
            ) {
                return Err(AuthenticatedTitleRuntimeError::NcaContentTypeMismatch {
                    expected: record.content_type,
                    actual: actual_content_type,
                });
            }
            let _ = filesystem_metadata;
            let _ = filesystem_metadata;
        }
    }
    Ok(())
}

/// Reads one file from a verified RomFS NCA within a package. The outer
/// package entry is selected by its CNMT content ID, its complete NCA hash is
/// streamed and compared with CNMT, and the NCA opener then checks Sign1 and
/// all IVFC levels before exposing the requested file bytes.
fn read_romfs_file_from_pfs0_package(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
    maximum_file_bytes: u64,
) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
    let cnmt = discover_verified_cnmt_from_pfs0_package(
        source,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
    )
    .map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
    let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    let matched = catalog.verify_nca_content_hash_default(&package, content_id)
        .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
    read_authenticated_nca_romfs_file(
        &matched,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        path,
        maximum_file_bytes,
    )
    .map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)
}

/// Reads one authenticated RomFS file range from a PFS0 package.
fn read_romfs_file_range_from_pfs0_package(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
    offset: u64,
    maximum_bytes: u64,
) -> Result<(u64, Vec<u8>), AuthenticatedTitleRuntimeError> {
    let cnmt = discover_verified_cnmt_from_pfs0_package(
        source, prod_keys_contents, title_keys_contents, filesystem_index,
    ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
    let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    let matched = catalog.verify_nca_content_hash_default(&package, content_id)
        .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
    crate::nca_filesystem::read_authenticated_nca_romfs_file_range(
        &matched, prod_keys_contents, title_keys_contents, filesystem_index,
        path, offset, maximum_bytes,
    ).map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)
}

/// Reads a bounded range from an authenticated NSP/PFS0 package or XCI secure
/// partition. The NCA and IVFC checks remain ahead of every returned range.
fn read_romfs_file_range_from_package_source(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
    offset: u64,
    maximum_bytes: u64,
) -> Result<(u64, Vec<u8>), AuthenticatedTitleRuntimeError> {
    if !source.is_stable() || source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        return read_romfs_file_range_from_pfs0_package(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path, offset, maximum_bytes,
        );
    }
    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    if source_len < XCI_CARD_MAGIC_OFFSET + 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let mut card_magic = [0u8; 4];
    source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &card_magic != b"HEAD" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let secure_source = XciSecurePackageSource::new(source)
        .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
    read_romfs_file_range_from_pfs0_package(
        &secure_source, content_id, prod_keys_contents, title_keys_contents,
        filesystem_index, path, offset, maximum_bytes,
    )
}

/// Reads an authenticated RomFS file from an NSP/PFS0 package or XCI secure
/// partition. This is a read-only content primitive; it does not register a
/// guest filesystem object or apply BKTR patch relocation.
fn read_romfs_file_from_package_source(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
    maximum_file_bytes: u64,
) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
    if !source.is_stable() || source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        return read_romfs_file_from_pfs0_package(
            source,
            content_id,
            prod_keys_contents,
            title_keys_contents,
            filesystem_index,
            path,
            maximum_file_bytes,
        );
    }

    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    if source_len < XCI_CARD_MAGIC_OFFSET + 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let mut card_magic = [0u8; 4];
    source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &card_magic != b"HEAD" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let secure_source = XciSecurePackageSource::new(source)
        .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
    read_romfs_file_from_pfs0_package(
        &secure_source,
        content_id,
        prod_keys_contents,
        title_keys_contents,
        filesystem_index,
        path,
        maximum_file_bytes,
    )
}

fn read_romfs_directory_from_pfs0_package(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
    let cnmt = discover_verified_cnmt_from_pfs0_package(
        source, prod_keys_contents, title_keys_contents, filesystem_index,
    ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
    let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    let matched = catalog.verify_nca_content_hash_default(&package, content_id)
        .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
    read_authenticated_nca_romfs_directory(
        &matched, prod_keys_contents, title_keys_contents, filesystem_index, path,
    ).map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)
}

fn read_romfs_entry_type_from_pfs0_package(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
) -> Result<RomFsEntryType, AuthenticatedTitleRuntimeError> {
    let cnmt = discover_verified_cnmt_from_pfs0_package(
        source, prod_keys_contents, title_keys_contents, filesystem_index,
    ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
    let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    let matched = catalog.verify_nca_content_hash_default(&package, content_id)
        .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
    read_authenticated_nca_romfs_entry_type(
        &matched, prod_keys_contents, title_keys_contents, filesystem_index, path,
    ).map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)
}

fn read_romfs_directory_from_package_source(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
    if !source.is_stable() || source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        return read_romfs_directory_from_pfs0_package(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        );
    }
    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    if source_len < XCI_CARD_MAGIC_OFFSET + 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let mut card_magic = [0u8; 4];
    source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &card_magic != b"HEAD" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let secure_source = XciSecurePackageSource::new(source)
        .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
    read_romfs_directory_from_pfs0_package(
        &secure_source, content_id, prod_keys_contents, title_keys_contents,
        filesystem_index, path,
    )
}

fn read_romfs_entry_type_from_package_source(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
) -> Result<RomFsEntryType, AuthenticatedTitleRuntimeError> {
    if !source.is_stable() || source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let source_len = source.len();
    let mut magic = [0u8; 4];
    source.read_exact_at(0, &mut magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic == b"PFS0" {
        return read_romfs_entry_type_from_pfs0_package(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        );
    }
    const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
    if source_len < XCI_CARD_MAGIC_OFFSET + 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let mut card_magic = [0u8; 4];
    source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &card_magic != b"HEAD" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let secure_source = XciSecurePackageSource::new(source)
        .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
    read_romfs_entry_type_from_pfs0_package(
        &secure_source, content_id, prod_keys_contents, title_keys_contents,
        filesystem_index, path,
    )
}

/// Validate the root directory of a selected Data NCA before publishing it
/// through AOC/FSP. A CNMT Data record alone does not prove that the NCA
/// contains a valid RomFS; this forces package hash, NCA signature and IVFC
/// validation before the title advertises the filesystem as mountable.
fn validate_authenticated_romfs_root(
    source: &dyn ReadAt,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<(), AuthenticatedTitleRuntimeError> {
    match read_romfs_entry_type_from_package_source(
        source, content_id, prod_keys_contents, title_keys_contents,
        filesystem_index, "",
    )? {
        RomFsEntryType::Directory => Ok(()),
        RomFsEntryType::File => Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedDirectory),
        )),
    }
}

fn romfs_path_prefixes(path: &str) -> Result<Vec<String>, AuthenticatedTitleRuntimeError> {
    let invalid = || AuthenticatedTitleRuntimeError::NcaFilesystem(
        NcaFilesystemOpenError::RomFs(RomFsError::InvalidPath),
    );
    if path.len() > crate::romfs::MAX_ROMFS_PATH_BYTES || path.contains('\0') {
        return Err(invalid());
    }
    let normalized = path.trim_matches('/');
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    let component_count = normalized.bytes().filter(|byte| *byte == b'/').count()
        .checked_add(1).ok_or_else(invalid)?;
    let mut components: Vec<&str> = Vec::new();
    components.try_reserve_exact(component_count).map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
        NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
    ))?;
    for component in normalized.split('/') {
        if component.is_empty() || component == "." || component == ".."
            || component.contains('\\')
        {
            return Err(invalid());
        }
        components.push(component);
    }
    let mut prefixes = Vec::new();
    prefixes.try_reserve_exact(components.len())
        .map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
        ))?;
    let mut prefix = String::new();
    for component in components {
        if !prefix.is_empty() {
            prefix.try_reserve(1).map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
                NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
            ))?;
            prefix.push('/');
        }
        prefix.try_reserve(component.len()).map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
        ))?;
        prefix.push_str(component);
        let mut copy = String::new();
        copy.try_reserve_exact(prefix.len()).map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
        ))?;
        copy.push_str(&prefix);
        prefixes.push(copy);
    }
    Ok(prefixes)
}

fn is_missing_romfs_entry(error: &AuthenticatedTitleRuntimeError) -> bool {
    matches!(
        error,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(
                RomFsError::FileNotFound | RomFsError::DirectoryNotFound
            )
        )
    )
}

fn merge_romfs_directory_entries(
    mut lower_priority: Vec<RomFsDirectoryEntry>,
    higher_priority: Vec<RomFsDirectoryEntry>,
) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
    for entry in higher_priority {
        if let Some(existing) = lower_priority.iter_mut().find(|value| value.name == entry.name) {
            *existing = entry;
        } else {
            lower_priority.try_reserve(1).map_err(|_| AuthenticatedTitleRuntimeError::NcaFilesystem(
                NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
            ))?;
            lower_priority.push(entry);
        }
    }
    lower_priority.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Ok(lower_priority)
}


/// Random-access NCA entry that owns its PFS0 package descriptor. The wrapper
/// exposes only the CNMT-selected entry and preserves FileSource fingerprint
/// checks for every read.
struct SharedPfs0NcaEntrySource {
    package: std::sync::Arc<FileSource>,
    package_len: u64,
    absolute_offset: u64,
    entry_size: u64,
}

impl ReadAt for SharedPfs0NcaEntrySource {
    fn len(&self) -> u64 {
        if self.is_stable() { self.entry_size } else { 0 }
    }

    fn is_stable(&self) -> bool {
        self.package.is_stable() && self.package.len() == self.package_len
    }

    fn read_at(&self, offset: u64, output: &mut [u8]) -> Result<(), crate::package::SourceReadError> {
        <Self as ReadAt>::read_exact_at(self, offset, output, self.entry_size)
    }

    fn read_exact_at(
        &self,
        offset: u64,
        output: &mut [u8],
        expected_source_len: u64,
    ) -> Result<(), crate::package::SourceReadError> {
        if expected_source_len != self.entry_size || !self.is_stable() {
            return Err(crate::package::SourceReadError::SourceChanged);
        }
        let requested = u64::try_from(output.len())
            .map_err(|_| crate::package::SourceReadError::OutOfBounds)?;
        if offset > self.entry_size || requested > self.entry_size - offset {
            return Err(crate::package::SourceReadError::OutOfBounds);
        }
        let absolute = self.absolute_offset.checked_add(offset)
            .ok_or(crate::package::SourceReadError::OutOfBounds)?;
        self.package.read_exact_at(absolute, output, self.package_len)
    }
}

struct AuthenticatedRomFsFileHandle {
    backing: std::sync::Arc<AuthenticatedNcaRomFsBacking>,
    file_offset: u64,
    file_size: u64,
}

impl crate::fsp_srv::FspReadOnlyFile for AuthenticatedRomFsFileHandle {
    fn file_size(&self) -> u64 { self.file_size }

    fn read_file_range(
        &self,
        offset: u64,
        maximum_bytes: u64,
    ) -> Result<Vec<u8>, crate::fsp_srv::FspError> {
        use crate::fsp_srv::FspError;
        if offset > self.file_size {
            return Err(FspError::InvalidOffset);
        }
        let count = usize::try_from(maximum_bytes.min(self.file_size - offset))
            .map_err(|_| FspError::FileTooLarge)?;
        let mut output = Vec::new();
        output.try_reserve_exact(count).map_err(|_| FspError::AllocationFailure)?;
        output.resize(count, 0);
        if count != 0 {
            let data_offset = self.file_offset.checked_add(offset)
                .ok_or(FspError::InvalidOffset)?;
            self.backing.read_at(data_offset, &mut output).map_err(|error| match error {
                crate::package::SourceReadError::SourceChanged => FspError::SourceChanged,
                crate::package::SourceReadError::OutOfBounds => FspError::InvalidOffset,
                crate::package::SourceReadError::ReadFailed => FspError::BackendFailure,
            })?;
        }
        Ok(output)
    }
}

fn open_authenticated_romfs_file_from_pfs0(
    package_source: &std::sync::Arc<FileSource>,
    content_id: &[u8; 16],
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
    path: &str,
) -> Result<std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyFile>, AuthenticatedTitleRuntimeError> {
    if !package_source.is_stable() || package_source.len() < 4 {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }
    let package_len = package_source.len();
    let mut magic = [0u8; 4];
    package_source.read_exact_at(0, &mut magic, package_len)
        .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if &magic != b"PFS0" {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }

    let cnmt = discover_verified_cnmt_from_pfs0_package(
        package_source.as_ref(), prod_keys_contents, title_keys_contents, filesystem_index,
    ).map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
    let package = Pfs0Archive::parse(package_source.as_ref())
        .map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
    let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)
        .map_err(AuthenticatedTitleRuntimeError::Catalog)?;
    let matched = catalog.verify_nca_content_hash_default(&package, content_id)
        .map_err(AuthenticatedTitleRuntimeError::NcaContentHash)?;
    if matched.content_id() != content_id {
        return Err(AuthenticatedTitleRuntimeError::NcaContentHash(
            NcaContentHashError::Catalog(CatalogValidationError::PackageEntryChanged),
        ));
    }
    let content = catalog.find_content(content_id)
        .ok_or(AuthenticatedTitleRuntimeError::NcaContentHash(
            NcaContentHashError::Catalog(CatalogValidationError::PackageEntryChanged),
        ))?;
    let package_entry = package.entries().get(content.package_entry_index)
        .ok_or(AuthenticatedTitleRuntimeError::NcaContentHash(
            NcaContentHashError::Catalog(CatalogValidationError::PackageEntryChanged),
        ))?;
    if package_entry.size != matched.size() {
        return Err(AuthenticatedTitleRuntimeError::NcaContentHash(
            NcaContentHashError::Catalog(CatalogValidationError::PackageEntryChanged),
        ));
    }
    let absolute_offset = package.data_region_offset()
        .checked_add(package_entry.offset)
        .ok_or(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
    if absolute_offset > package_len || matched.size() > package_len - absolute_offset {
        return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
    }

    let nca_entry: std::sync::Arc<dyn ReadAt + Send + Sync> =
        std::sync::Arc::new(SharedPfs0NcaEntrySource {
            package: std::sync::Arc::clone(package_source),
            package_len,
            absolute_offset,
            entry_size: matched.size(),
        });
    let backing = std::sync::Arc::new(open_authenticated_nca_romfs_backing(
        nca_entry, prod_keys_contents, title_keys_contents, filesystem_index,
    ).map_err(AuthenticatedTitleRuntimeError::NcaFilesystem)?);

    let prefixes = romfs_path_prefixes(path)?;
    if prefixes.is_empty() {
        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
        ));
    }
    let archive = RomFsArchive::parse(backing.as_ref())
        .map_err(|error| AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(error),
        ))?;
    let mut found_file = false;
    for (index, prefix) in prefixes.iter().enumerate() {
        match archive.entry_type(prefix) {
            Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                    NcaFilesystemOpenError::RomFs(RomFsError::ExpectedDirectory),
                ));
            }
            Ok(RomFsEntryType::File) => {
                found_file = true;
                break;
            }
            Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                    NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
                ));
            }
            Ok(RomFsEntryType::Directory) => {}
            Err(RomFsError::FileNotFound | RomFsError::DirectoryNotFound) => {}
            Err(error) => return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                NcaFilesystemOpenError::RomFs(error),
            )),
        }
    }
    if !found_file {
        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::FileNotFound),
        ));
    }
    let file = archive.open_file(path)
        .map_err(|error| AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(error),
        ))?;
    let file_offset = file.data_offset();
    let file_size = file.file_size();
    drop(file);
    drop(archive);
    Ok(std::sync::Arc::new(AuthenticatedRomFsFileHandle {
        backing,
        file_offset,
        file_size,
    }))
}

struct RetainedFspKeyBytes(Vec<u8>);

impl Drop for RetainedFspKeyBytes {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

fn copy_retained_fsp_key_bytes(
    bytes: &[u8],
) -> Result<std::sync::Arc<RetainedFspKeyBytes>, AuthenticatedTitleRuntimeError> {
    let mut owned = Vec::new();
    owned.try_reserve_exact(bytes.len())
        .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
    owned.extend_from_slice(bytes);
    Ok(std::sync::Arc::new(RetainedFspKeyBytes(owned)))
}

fn map_authenticated_romfs_error_to_fsp(
    error: &AuthenticatedTitleRuntimeError,
) -> crate::fsp_srv::FspError {
    use crate::fsp_srv::FspError;
    match error {
        AuthenticatedTitleRuntimeError::NcaFilesystem(NcaFilesystemOpenError::SourceChanged) => {
            FspError::SourceChanged
        }
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::InvalidPath),
        ) => FspError::InvalidPath,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::FileNotFound | RomFsError::DirectoryNotFound),
        ) => FspError::NotFound,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
        ) => FspError::NotFile,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedDirectory),
        ) => FspError::NotDirectory,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::AllocationFailure),
        ) => FspError::AllocationFailure,
        AuthenticatedTitleRuntimeError::NcaFilesystem(
            NcaFilesystemOpenError::RomFs(RomFsError::FileTooLarge),
        ) => FspError::FileTooLarge,
        _ => FspError::BackendFailure,
    }
}

/// Package-backed FSP view. The only content IDs accepted by this type are
/// selected from digest-verified CNMT Data records and re-verified against the
/// package catalog, NCA signatures and IVFC tree on each newly opened item.
struct AuthenticatedTitleRomFsBackend {
    base_source: std::sync::Arc<FileSource>,
    update_source: Option<std::sync::Arc<FileSource>>,
    base_content_id: [u8; 16],
    update_content_id: Option<[u8; 16]>,
    prod_keys: std::sync::Arc<RetainedFspKeyBytes>,
    title_keys: Option<std::sync::Arc<RetainedFspKeyBytes>>,
    filesystem_index: usize,
}

impl AuthenticatedTitleRomFsBackend {
    fn prod_keys_contents(&self) -> &[u8] {
        &self.prod_keys.0
    }

    fn title_keys_contents(&self) -> Option<&[u8]> {
        self.title_keys.as_ref().map(|keys| keys.0.as_slice())
    }

    fn entry_type_inner(&self, path: &str) -> Result<RomFsEntryType, AuthenticatedTitleRuntimeError> {
        if let (Some(update_source), Some(update_content_id)) =
            (self.update_source.as_ref(), self.update_content_id.as_ref())
        {
            let prefixes = romfs_path_prefixes(path)?;
            for (index, prefix) in prefixes.iter().enumerate() {
                match read_romfs_entry_type_from_package_source(
                    update_source, update_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, prefix,
                ) {
                    Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(entry_type) if index + 1 == prefixes.len() => return Ok(entry_type),
                    // The final File arm is unreachable for a non-empty valid
                    // prefix list, but keeps the guarded match exhaustive.
                    Ok(RomFsEntryType::File) => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(RomFsEntryType::Directory) => {}
                    Err(error) if is_missing_romfs_entry(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        read_romfs_entry_type_from_package_source(
            &self.base_source, &self.base_content_id, self.prod_keys_contents(),
            self.title_keys_contents(), self.filesystem_index, path,
        )
    }

    fn read_file_inner(
        &self,
        path: &str,
        maximum_file_bytes: u64,
    ) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
        if let (Some(update_source), Some(update_content_id)) =
            (self.update_source.as_ref(), self.update_content_id.as_ref())
        {
            let prefixes = romfs_path_prefixes(path)?;
            for (index, prefix) in prefixes.iter().enumerate() {
                match read_romfs_entry_type_from_package_source(
                    update_source, update_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, prefix,
                ) {
                    Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(RomFsEntryType::File) => {
                        return read_romfs_file_from_package_source(
                            update_source, update_content_id, self.prod_keys_contents(),
                            self.title_keys_contents(), self.filesystem_index, path,
                            maximum_file_bytes,
                        );
                    }
                    Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
                        ));
                    }
                    Ok(RomFsEntryType::Directory) => {}
                    Err(error) if is_missing_romfs_entry(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        read_romfs_file_from_package_source(
            &self.base_source, &self.base_content_id, self.prod_keys_contents(),
            self.title_keys_contents(), self.filesystem_index, path, maximum_file_bytes,
        )
    }

    fn read_file_range_inner(
        &self,
        path: &str,
        offset: u64,
        maximum_bytes: u64,
    ) -> Result<(u64, Vec<u8>), AuthenticatedTitleRuntimeError> {
        if let (Some(update_source), Some(update_content_id)) =
            (self.update_source.as_ref(), self.update_content_id.as_ref())
        {
            let prefixes = romfs_path_prefixes(path)?;
            for (index, prefix) in prefixes.iter().enumerate() {
                match read_romfs_entry_type_from_package_source(
                    update_source, update_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, prefix,
                ) {
                    Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(RomFsEntryType::File) => {
                        return read_romfs_file_range_from_package_source(
                            update_source, update_content_id, self.prod_keys_contents(),
                            self.title_keys_contents(), self.filesystem_index, path,
                            offset, maximum_bytes,
                        );
                    }
                    Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
                        ));
                    }
                    Ok(RomFsEntryType::Directory) => {}
                    Err(error) if is_missing_romfs_entry(&error) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        read_romfs_file_range_from_package_source(
            &self.base_source, &self.base_content_id, self.prod_keys_contents(),
            self.title_keys_contents(), self.filesystem_index, path, offset, maximum_bytes,
        )
    }

    fn open_file_handle_inner(
        &self,
        path: &str,
    ) -> Result<Option<std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyFile>>, AuthenticatedTitleRuntimeError> {
        if let (Some(update_source), Some(update_content_id)) =
            (self.update_source.as_ref(), self.update_content_id.as_ref())
        {
            match open_authenticated_romfs_file_from_pfs0(
                update_source, update_content_id, self.prod_keys_contents(),
                self.title_keys_contents(), self.filesystem_index, path,
            ) {
                Ok(handle) => return Ok(Some(handle)),
                Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat) => return Ok(None),
                Err(error) if is_missing_romfs_entry(&error) => {}
                Err(error) => return Err(error),
            }
        }
        match open_authenticated_romfs_file_from_pfs0(
            &self.base_source, &self.base_content_id, self.prod_keys_contents(),
            self.title_keys_contents(), self.filesystem_index, path,
        ) {
            Ok(handle) => Ok(Some(handle)),
            Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read_directory_inner(
        &self,
        path: &str,
    ) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
        if let (Some(update_source), Some(update_content_id)) =
            (self.update_source.as_ref(), self.update_content_id.as_ref())
        {
            let prefixes = romfs_path_prefixes(path)?;
            let mut update_directory_exists = prefixes.is_empty();
            for (index, prefix) in prefixes.iter().enumerate() {
                match read_romfs_entry_type_from_package_source(
                    update_source, update_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, prefix,
                ) {
                    Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(RomFsEntryType::File) if index + 1 == prefixes.len() => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::ExpectedDirectory),
                        ));
                    }
                    Ok(RomFsEntryType::File) => {
                        return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                            NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                        ));
                    }
                    Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                        update_directory_exists = true;
                    }
                    Ok(RomFsEntryType::Directory) => {}
                    Err(error) if is_missing_romfs_entry(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            if update_directory_exists {
                let update_entries = read_romfs_directory_from_package_source(
                    update_source, update_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, path,
                )?;
                let base_entries = match read_romfs_entry_type_from_package_source(
                    &self.base_source, &self.base_content_id, self.prod_keys_contents(),
                    self.title_keys_contents(), self.filesystem_index, path,
                ) {
                    Ok(RomFsEntryType::Directory) => read_romfs_directory_from_package_source(
                        &self.base_source, &self.base_content_id, self.prod_keys_contents(),
                        self.title_keys_contents(), self.filesystem_index, path,
                    )?,
                    Ok(RomFsEntryType::File) => Vec::new(),
                    Err(error) if is_missing_romfs_entry(&error) => Vec::new(),
                    Err(error) => return Err(error),
                };
                return merge_romfs_directory_entries(base_entries, update_entries);
            }
        }
        read_romfs_directory_from_package_source(
            &self.base_source, &self.base_content_id, self.prod_keys_contents(),
            self.title_keys_contents(), self.filesystem_index, path,
        )
    }
}

impl crate::fsp_srv::FspReadOnlyBackend for AuthenticatedTitleRomFsBackend {
    fn open_file_handle(
        &self,
        path: &str,
    ) -> Result<Option<std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyFile>>, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        self.open_file_handle_inner(&path)
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))
    }

    fn entry_type(
        &self,
        path: &str,
    ) -> Result<crate::fsp_srv::FspEntryType, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        self.entry_type_inner(&path)
            .map(|entry_type| match entry_type {
                RomFsEntryType::File => crate::fsp_srv::FspEntryType::File,
                RomFsEntryType::Directory => crate::fsp_srv::FspEntryType::Directory,
            })
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))
    }

    fn read_file(
        &self,
        path: &str,
        maximum_bytes: u64,
    ) -> Result<std::sync::Arc<[u8]>, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        let maximum_bytes = maximum_bytes.min(crate::fsp_srv::MAX_FSP_OPEN_FILE_BYTES);
        let bytes = self.read_file_inner(&path, maximum_bytes)
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))?;
        Ok(std::sync::Arc::from(bytes))
    }

    fn file_size(&self, path: &str) -> Result<u64, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        self.read_file_range_inner(&path, 0, 0)
            .map(|(file_size, _)| file_size)
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))
    }

    fn read_file_range(
        &self,
        path: &str,
        offset: u64,
        maximum_bytes: u64,
    ) -> Result<Vec<u8>, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        self.read_file_range_inner(&path, offset, maximum_bytes)
            .map(|(_, bytes)| bytes)
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))
    }

    fn read_directory(
        &self,
        path: &str,
    ) -> Result<Vec<crate::fsp_srv::FspDirectoryEntry>, crate::fsp_srv::FspError> {
        let path = crate::fsp_srv::normalize_fsp_path(path)
            .map_err(|_| crate::fsp_srv::FspError::InvalidPath)?;
        let entries = self.read_directory_inner(&path)
            .map_err(|error| map_authenticated_romfs_error_to_fsp(&error))?;
        let mut output = Vec::new();
        output.try_reserve_exact(entries.len())
            .map_err(|_| crate::fsp_srv::FspError::AllocationFailure)?;
        for entry in entries {
            output.push(crate::fsp_srv::FspDirectoryEntry {
                name: entry.name,
                entry_type: match entry.entry_type {
                    RomFsEntryType::File => crate::fsp_srv::FspEntryType::File,
                    RomFsEntryType::Directory => crate::fsp_srv::FspEntryType::Directory,
                },
                file_size: entry.file_size,
            });
        }
        Ok(output)
    }
}

fn add_on_content_index(
    application_id: u64,
    title_id: u64,
) -> Result<u32, AuthenticatedTitleRuntimeError> {
    let base_title_id = (application_id & !0x1fff)
        .checked_add(0x1000)
        .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
    let index = title_id.checked_sub(base_title_id)
        .filter(|value| *value > 0 && *value <= 0x7ff)
        .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
    u32::try_from(index).map_err(|_| AuthenticatedTitleRuntimeError::InvalidConfiguration)
}

fn select_authenticated_romfs_data_content_id(
    source: &dyn ReadAt,
    cnmt: &VerifiedCnmt,
    prod_keys_contents: &[u8],
    title_keys_contents: Option<&[u8]>,
    filesystem_index: usize,
) -> Result<Option<[u8; 16]>, AuthenticatedTitleRuntimeError> {
    let mut selected = None;
    for record in cnmt.content_records().iter()
        .filter(|record| record.content_type == crate::cnmt::CNMT_CONTENT_TYPE_DATA)
    {
        match read_romfs_directory_from_package_source(
            source, &record.content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, "",
        ) {
            Ok(_) => {
                if selected.is_some() {
                    return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
                }
                selected = Some(record.content_id);
            }
            Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                NcaFilesystemOpenError::UnexpectedFileSystemType { .. },
            )) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(selected)
}

/// One authenticated title instance. The coordinator owns the process,
/// address space, scheduler, synchronization runtime and thread resources.
pub struct AuthenticatedTitleRuntime {
    coordinator: GuestProcessSessionCoordinator,
    token: GuestProcessToken,
    loaded_program: LoadedAuthenticatedProgramNso,
    thread_policy: AuthenticatedGuestThreadCreatePolicy,
    dispatcher: GuestSvcDispatcher,
    /// Bounded per-title cache keyed by exact guest shader allocation identity
    /// and region revision. A mapping reuse or content write cannot hit stale SPIR-V.
    guest_graphics_shader_cache: std::collections::HashMap<
        GuestGraphicsShaderCacheKey,
        std::sync::Arc<CompiledGuestGraphicsShaderPair>,
    >,
    /// Shared pool ledger for fixed 4 GiB-mode application/applet/system limits.
    /// Test runtimes built around pre-existing synthetic GuestMemory may omit it.
    memory_pools: Option<GuestMemoryPools>,
    /// Authenticated update/DLC relationship selection and mounted guest content.
    /// Verified add-on Data RomFS backends are retained and registered with the
    /// process-owned FSP-SRV/AOC routes for the active title lifetime.
    resolved_content_set: Option<ResolvedTitleContentSet>,
    /// Immutable package sources remain open for the complete title-session
    /// lifetime so a guest filesystem service can expose authenticated content
    /// without reopening mutable user-selected paths.
    retained_base_package: Option<std::sync::Arc<FileSource>>,
    retained_update_packages: Vec<std::sync::Arc<FileSource>>,
    retained_add_on_packages: Vec<std::sync::Arc<FileSource>>,
    authenticated_fsp_backend: Option<std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend>>,
    authenticated_add_on_content_indices: Vec<u32>,
    authenticated_add_on_fsp_backends: Vec<(
        u64,
        std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend>,
    )>,
    released: bool,
}

impl AuthenticatedTitleRuntime {
    /// Discover and authenticate metadata from an NSP/PFS0 source.
    ///
    /// Use load_from_package_source for automatic NSP/XCI detection. This
    /// explicit entry point accepts PFS0 only. Package data is streamed through
    /// ReadAt rather than copied into memory. Meta NCA Sign1, section integrity,
    /// CNMT trailing digest, full package catalog reconciliation, Program NCA
    /// hash, NPDM ACID, NCA Sign2 and NSO loading remain mandatory.
    pub fn load_from_pfs0_source(
        source: &dyn ReadAt,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        config.validate()?;
        let cnmt = discover_verified_cnmt_from_pfs0_package(
            source,
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )
        .map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
        let package = Pfs0Archive::parse(source).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
        Self::load_from_verified_package(
            &package,
            &cnmt,
            prod_keys_contents,
            title_keys_contents,
            config,
        )
    }

    /// Detect an NSP/PFS0 or XCI container and authenticate its selected title.
    ///
    /// XCI secure-partition files are exposed through a bounded virtual PFS0
    /// catalog. File payloads remain random-access views over the original XCI;
    /// the package is never materialized into a second large allocation.
    pub fn load_from_package_source(
        source: &dyn ReadAt,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        if !source.is_stable() || source.len() < 4 {
            return Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat);
        }
        let source_len = source.len();
        let mut magic = [0u8; 4];
        source.read_exact_at(0, &mut magic, source_len)
            .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
        if &magic == b"PFS0" {
            return Self::load_from_pfs0_source(
                source,
                prod_keys_contents,
                title_keys_contents,
                config,
            );
        }

        // XCI has no leading magic: its card header is at 0x1000 and begins
        // with HEAD at 0x1100. The parser verifies the root and secure HFS0.
        const XCI_CARD_MAGIC_OFFSET: u64 = 0x1100;
        if source_len >= XCI_CARD_MAGIC_OFFSET + 4 {
            let mut card_magic = [0u8; 4];
            source.read_exact_at(XCI_CARD_MAGIC_OFFSET, &mut card_magic, source_len)
                .map_err(|_| AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)?;
            if &card_magic == b"HEAD" {
                return Self::load_from_xci_source(
                    source,
                    prod_keys_contents,
                    title_keys_contents,
                    config,
                );
            }
        }
        Err(AuthenticatedTitleRuntimeError::UnsupportedPackageFormat)
    }

    /// Authenticate and load a program from an XCI secure partition.
    ///
    /// The HFS0 directory is adapted to a synthetic PFS0 metadata table. The
    /// table contains only names, offsets and sizes; reads are translated to
    /// the original XCI file ranges. Existing CNMT, NCA Sign1/Sign2, filesystem
    /// integrity, NPDM and NSO gates are therefore shared with NSP loading.
    pub fn load_from_xci_source(
        source: &dyn ReadAt,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        config.validate()?;
        let secure_package = XciSecurePackageSource::new(source)
            .map_err(AuthenticatedTitleRuntimeError::XciPackageSource)?;
        let cnmt = discover_verified_cnmt_from_pfs0_package(
            &secure_package,
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )
        .map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
        let package = Pfs0Archive::parse(&secure_package)
            .map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
        Self::load_from_verified_package(
            &package,
            &cnmt,
            prod_keys_contents,
            title_keys_contents,
            config,
        )
    }

    /// Load a base application plus optional update and AddOnContent packages.
    ///
    /// Each package's metadata NCA, NCA section integrity, CNMT digest, title
    /// relationship and package catalog are validated before selection. The
    /// highest matching Patch version is used as the executable package; if no
    /// update is supplied, the base package is used. Available authenticated
    /// Data RomFS content is exposed through the process-owned FSP-SRV/AOC
    /// filesystem routes. Unsupported or absent Data RomFS layers are not
    /// advertised as mounted.
    pub fn load_from_content_package_set(
        base_source: &dyn ReadAt,
        update_sources: &[&dyn ReadAt],
        add_on_sources: &[&dyn ReadAt],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<(Self, ResolvedTitleContentSet), AuthenticatedTitleRuntimeError> {
        config.validate()?;

        let base_cnmt = discover_verified_cnmt_from_package_source(
            base_source,
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )?;
        // Validate every declared base NCA against the digest-authenticated
        // CNMT record before selecting any replacement content.
        validate_content_package_catalog(
            base_source,
            &base_cnmt,
            true,
            false,
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )?;

        let mut update_cnmt_values = Vec::new();
        update_cnmt_values.try_reserve_exact(update_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for source in update_sources {
            let cnmt = discover_verified_cnmt_from_package_source(
                *source,
                prod_keys_contents,
                title_keys_contents,
                config.filesystem_index,
            )?;
            // Updates may replace more than the executable NCA. Verify every
            // payload so a corrupt patch cannot be partially accepted.
            validate_content_package_catalog(
                *source, &cnmt, true, true,
                prod_keys_contents, title_keys_contents, config.filesystem_index,
            )?;
            update_cnmt_values.push(cnmt);
        }

        let mut add_on_cnmt_values = Vec::new();
        add_on_cnmt_values.try_reserve_exact(add_on_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for source in add_on_sources {
            let cnmt = discover_verified_cnmt_from_package_source(
                *source,
                prod_keys_contents,
                title_keys_contents,
                config.filesystem_index,
            )?;
            // DLC content is not considered available until every package NCA
            // matches its authenticated CNMT SHA-256 and declared size.
            validate_content_package_catalog(
                *source, &cnmt, true, false,
                prod_keys_contents, title_keys_contents, config.filesystem_index,
            )?;
            add_on_cnmt_values.push(cnmt);
        }

        let mut update_refs: Vec<&VerifiedCnmt> = Vec::new();
        update_refs.try_reserve_exact(update_cnmt_values.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for cnmt in &update_cnmt_values {
            update_refs.push(cnmt);
        }
        let mut add_on_refs: Vec<&VerifiedCnmt> = Vec::new();
        add_on_refs.try_reserve_exact(add_on_cnmt_values.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for cnmt in &add_on_cnmt_values {
            add_on_refs.push(cnmt);
        }
        let resolved = resolve_verified_content_set(
            &base_cnmt,
            &update_refs,
            &add_on_refs,
        )
        .map_err(AuthenticatedTitleRuntimeError::ContentSetResolution)?;

        let selected_source = match resolved.update_package_index {
            Some(index) => *update_sources.get(index)
                .ok_or(AuthenticatedTitleRuntimeError::ContentSetResolution(
                    ContentSetResolutionError::AllocationFailure,
                ))?,
            None => base_source,
        };
        let mut runtime = Self::load_from_package_source(
            selected_source,
            prod_keys_contents,
            title_keys_contents,
            config,
        )?;
        runtime.resolved_content_set = Some(resolved.clone());
        Ok((runtime, resolved))
    }

    /// Owned-source variant of package-set launch. All source descriptors are
    /// transferred into the runtime after validation and retained until the
    /// title session is stopped/released.
    pub fn load_from_owned_content_package_set(
        base_source: FileSource,
        update_sources: Vec<FileSource>,
        add_on_sources: Vec<FileSource>,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<(Self, ResolvedTitleContentSet), AuthenticatedTitleRuntimeError> {
        let mut update_refs: Vec<&dyn ReadAt> = Vec::new();
        update_refs.try_reserve_exact(update_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for source in &update_sources {
            update_refs.push(source);
        }

        let mut add_on_refs: Vec<&dyn ReadAt> = Vec::new();
        add_on_refs.try_reserve_exact(add_on_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::ContentSetResolution(
                ContentSetResolutionError::AllocationFailure,
            ))?;
        for source in &add_on_sources {
            add_on_refs.push(source);
        }

        let filesystem_index = config.filesystem_index;
        let (mut runtime, resolved) = Self::load_from_content_package_set(
            &base_source,
            &update_refs,
            &add_on_refs,
            prod_keys_contents,
            title_keys_contents,
            config,
        )?;

        // Select RomFS strictly from authenticated CNMT Data records. The
        // Program NCA is never guessed to be a filesystem container.
        let base_cnmt = discover_verified_cnmt_from_package_source(
            &base_source, prod_keys_contents, title_keys_contents, filesystem_index,
        )?;
        let base_romfs_content_id = select_authenticated_romfs_data_content_id(
            &base_source, &base_cnmt, prod_keys_contents, title_keys_contents, filesystem_index,
        )?;

        let selected_update = if let Some(index) = resolved.update_package_index {
            let update_source = update_sources.get(index)
                .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
            let update_cnmt = discover_verified_cnmt_from_package_source(
                update_source, prod_keys_contents, title_keys_contents, filesystem_index,
            )?;
            let update_content_id = select_authenticated_romfs_data_content_id(
                update_source, &update_cnmt, prod_keys_contents, title_keys_contents,
                filesystem_index,
            )?;
            update_content_id.map(|content_id| (index, content_id))
        } else {
            None
        };

        let retained_base = std::sync::Arc::new(base_source);
        let mut retained_updates = Vec::new();
        retained_updates.try_reserve_exact(update_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
        for source in update_sources {
            retained_updates.push(std::sync::Arc::new(source));
        }
        let mut retained_add_ons = Vec::new();
        retained_add_ons.try_reserve_exact(add_on_sources.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
        for source in add_on_sources {
            retained_add_ons.push(std::sync::Arc::new(source));
        }

        let retained_prod_keys = if base_romfs_content_id.is_some() || !resolved.add_ons.is_empty() {
            Some(copy_retained_fsp_key_bytes(prod_keys_contents)?)
        } else {
            None
        };
        let retained_title_keys = if retained_prod_keys.is_some() {
            title_keys_contents.map(copy_retained_fsp_key_bytes).transpose()?
        } else {
            None
        };

        if let Some(base_content_id) = base_romfs_content_id {
            validate_authenticated_romfs_root(
                retained_base.as_ref(), &base_content_id, prod_keys_contents,
                title_keys_contents, filesystem_index,
            )?;
            let (update_source, update_content_id) = match selected_update {
                Some((index, content_id)) => (
                    Some(retained_updates.get(index)
                        .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?.clone()),
                    Some(content_id),
                ),
                None => (None, None),
            };
            if let (Some(update_source), Some(update_content_id)) =
                (update_source.as_ref(), update_content_id.as_ref())
            {
                validate_authenticated_romfs_root(
                    update_source.as_ref(), update_content_id, prod_keys_contents,
                    title_keys_contents, filesystem_index,
                )?;
            }
            let prod_keys = retained_prod_keys.as_ref()
                .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?.clone();
            let backend: std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend> =
                std::sync::Arc::new(AuthenticatedTitleRomFsBackend {
                    base_source: retained_base.clone(), update_source, base_content_id,
                    update_content_id, prod_keys, title_keys: retained_title_keys.clone(),
                    filesystem_index,
                });
            runtime.coordinator.mount_read_only_fsp_filesystem(&runtime.token, backend.clone())?;
            runtime.authenticated_fsp_backend = Some(backend);
        }

        let mut add_on_indices = Vec::new();
        add_on_indices.try_reserve_exact(resolved.add_ons.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
        let mut add_on_backends: Vec<(
            u64,
            std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend>,
        )> = Vec::new();
        add_on_backends.try_reserve_exact(resolved.add_ons.len())
            .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
        for add_on in &resolved.add_ons {
            let add_on_index = add_on_content_index(resolved.application_id, add_on.title_id)?;
            let add_on_source = retained_add_ons.get(add_on.package_index)
                .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
            let add_on_cnmt = discover_verified_cnmt_from_package_source(
                add_on_source.as_ref(), prod_keys_contents, title_keys_contents, filesystem_index,
            )?;
            let add_on_content_id = select_authenticated_romfs_data_content_id(
                add_on_source.as_ref(), &add_on_cnmt, prod_keys_contents,
                title_keys_contents, filesystem_index,
            )?;
            if let Some(content_id) = add_on_content_id {
                validate_authenticated_romfs_root(
                    add_on_source.as_ref(), &content_id, prod_keys_contents,
                    title_keys_contents, filesystem_index,
                )?;
                let prod_keys = retained_prod_keys.as_ref()
                    .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?.clone();
                let backend: std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend> =
                    std::sync::Arc::new(AuthenticatedTitleRomFsBackend {
                        base_source: add_on_source.clone(), update_source: None,
                        base_content_id: content_id, update_content_id: None, prod_keys,
                        title_keys: retained_title_keys.clone(), filesystem_index,
                    });
                // Only advertise an index after its authenticated RomFS
                // backend exists; otherwise a game could list DLC that FSP
                // cannot actually open.
                add_on_indices.push(add_on_index);
                add_on_backends.push((add_on.title_id, backend));
            }
        }
        runtime.coordinator.mount_add_on_content_filesystems(
            &runtime.token, resolved.application_id,
            add_on_indices.clone(), add_on_backends.clone(),
        )?;
        runtime.authenticated_add_on_content_indices = add_on_indices;
        runtime.authenticated_add_on_fsp_backends = add_on_backends;

        runtime.retained_base_package = Some(retained_base);
        runtime.retained_update_packages = retained_updates;
        runtime.retained_add_on_packages = retained_add_ons;
        Ok((runtime, resolved))
    }

    /// The authenticated base source for the active title.
    pub fn retained_base_package_source(&self) -> Option<&dyn ReadAt> {
        self.retained_base_package.as_ref().map(|source| source.as_ref() as &dyn ReadAt)
    }

    /// Authenticated update source by the original input-order index.
    pub fn retained_update_package_source(&self, index: usize) -> Option<&dyn ReadAt> {
        self.retained_update_packages.get(index).map(|source| source.as_ref() as &dyn ReadAt)
    }

    /// Authenticated add-on source by the original input-order index.
    pub fn retained_add_on_package_source(&self, index: usize) -> Option<&dyn ReadAt> {
        self.retained_add_on_packages.get(index).map(|source| source.as_ref() as &dyn ReadAt)
    }

    /// Mount an explicitly authenticated immutable RomFS backend into this title's
    /// process-owned Horizon FSP-SRV. The backend must have completed package,
    /// NCA Sign1 and IVFC verification before it is passed here.
    pub fn mount_read_only_fsp_filesystem(
        &mut self,
        backend: std::sync::Arc<dyn crate::fsp_srv::FspReadOnlyBackend>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.mount_read_only_fsp_filesystem(&self.token, backend)?;
        Ok(())
    }

    /// Reattach the package-authenticated base/update RomFS backend after an
    /// explicit unmount. This never accepts caller-provided content IDs or keys.
    pub fn mount_authenticated_title_filesystem(
        &mut self,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        if let Some(backend) = self.authenticated_fsp_backend.clone() {
            self.coordinator.mount_read_only_fsp_filesystem(&self.token, backend)?;
        }
        if let Some(content_set) = self.resolved_content_set.as_ref() {
            self.coordinator.mount_add_on_content_filesystems(
                &self.token, content_set.application_id,
                self.authenticated_add_on_content_indices.clone(),
                self.authenticated_add_on_fsp_backends.clone(),
            )?;
        }
        if self.authenticated_fsp_backend.is_none() && self.resolved_content_set.is_none() {
            return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
        }
        Ok(())
    }

    pub fn authenticated_title_filesystem_available(&self) -> bool {
        (self.authenticated_fsp_backend.is_some() || self.resolved_content_set.is_some())
            && !self.released
    }

    pub fn authenticated_add_on_content_indices(&self) -> &[u32] {
        &self.authenticated_add_on_content_indices
    }

    pub fn unmount_read_only_fsp_filesystem(
        &mut self,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.unmount_read_only_fsp_filesystem(&self.token)?;
        Ok(())
    }

    /// Read an authenticated file from one NCA RomFS in the base package.
    /// content_id is a CNMT content ID from that same package.
    pub fn read_base_romfs_file(
        &self,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
        maximum_file_bytes: u64,
    ) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let source = self.retained_base_package.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_file_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path, maximum_file_bytes,
        )
    }

    /// Read an authenticated file from an originally selected update package.
    /// BKTR patch sections are rejected until their relocation layer exists.
    pub fn read_update_romfs_file(
        &self,
        package_index: usize,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
        maximum_file_bytes: u64,
    ) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let source = self.retained_update_packages.get(package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_file_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path, maximum_file_bytes,
        )
    }

    /// Read an authenticated file from an originally selected AddOnContent
    /// package. Guest-visible access is separately routed through the mounted
    /// process-owned FSP-SRV/AOC backend.
    pub fn read_add_on_romfs_file(
        &self,
        package_index: usize,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
        maximum_file_bytes: u64,
    ) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let source = self.retained_add_on_packages.get(package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_file_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path, maximum_file_bytes,
        )
    }

    /// Enumerate the verified base RomFS directory for one CNMT content ID.
    pub fn read_base_romfs_directory(
        &self,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
    ) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        let source = self.retained_base_package.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_directory_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        )
    }

    /// Enumerate a verified RomFS directory from an originally selected update.
    /// BKTR-relocated sections remain fail-closed until their relocation reader exists.
    pub fn read_update_romfs_directory(
        &self,
        package_index: usize,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
    ) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        let source = self.retained_update_packages.get(package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_directory_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        )
    }

    /// Enumerate an authenticated add-on RomFS without merging it into the base
    /// title namespace. Add-on content remains a separately addressed layer.
    pub fn read_add_on_romfs_directory(
        &self,
        package_index: usize,
        content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
    ) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        let source = self.retained_add_on_packages.get(package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        read_romfs_directory_from_package_source(
            source, content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        )
    }

    /// Read one file through the selected base-plus-update content view.
    /// A matching selected update entry takes precedence; a missing update
    /// entry falls through to the base, while an update file at an ancestor
    /// blocks traversal into the lower-priority base directory.
        #[allow(clippy::too_many_arguments)]
    pub fn read_title_romfs_file(
        &self,
        update_package_index: usize,
        base_content_id: &[u8; 16],
        update_content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
        maximum_file_bytes: u64,
    ) -> Result<Vec<u8>, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        if self.resolved_content_set.as_ref()
            .and_then(|set| set.update_package_index) != Some(update_package_index)
        {
            return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
        }
        let update = self.retained_update_packages.get(update_package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        let prefixes = romfs_path_prefixes(path)?;
        for (index, prefix) in prefixes.iter().enumerate() {
            match read_romfs_entry_type_from_package_source(
                update, update_content_id, prod_keys_contents,
                title_keys_contents, filesystem_index, prefix,
            ) {
                Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                    return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                        NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                    ));
                }
                Ok(RomFsEntryType::File) => {
                    return read_romfs_file_from_package_source(
                        update, update_content_id, prod_keys_contents,
                        title_keys_contents, filesystem_index, path, maximum_file_bytes,
                    );
                }
                Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                    return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                        NcaFilesystemOpenError::RomFs(RomFsError::ExpectedFile),
                    ));
                }
                Ok(RomFsEntryType::Directory) => {}
                Err(error) if is_missing_romfs_entry(&error) => {}
                Err(error) => return Err(error),
            }
        }
        read_romfs_file_from_package_source(
            self.retained_base_package.as_ref()
                .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?,
            base_content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path, maximum_file_bytes,
        )
    }

    /// Enumerate a merged base-plus-update directory. Entries with matching
    /// names are replaced by the selected update; newly-added entries are
    /// retained. A file/directory type change at the target path is respected.
        #[allow(clippy::too_many_arguments)]
    pub fn read_title_romfs_directory(
        &self,
        update_package_index: usize,
        base_content_id: &[u8; 16],
        update_content_id: &[u8; 16],
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        filesystem_index: usize,
        path: &str,
    ) -> Result<Vec<RomFsDirectoryEntry>, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        if self.resolved_content_set.as_ref()
            .and_then(|set| set.update_package_index) != Some(update_package_index)
        {
            return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
        }
        let update = self.retained_update_packages.get(update_package_index)
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        let prefixes = romfs_path_prefixes(path)?;
        let mut update_directory_exists = prefixes.is_empty();
        for (index, prefix) in prefixes.iter().enumerate() {
            match read_romfs_entry_type_from_package_source(
                update, update_content_id, prod_keys_contents,
                title_keys_contents, filesystem_index, prefix,
            ) {
                Ok(RomFsEntryType::File) if index + 1 < prefixes.len() => {
                    return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                        NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                    ));
                }
                Ok(RomFsEntryType::File) if index + 1 == prefixes.len() => {
                    return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                        NcaFilesystemOpenError::RomFs(RomFsError::ExpectedDirectory),
                    ));
                }
                Ok(RomFsEntryType::File) => {
                    return Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                        NcaFilesystemOpenError::RomFs(RomFsError::DirectoryNotFound),
                    ));
                }
                Ok(RomFsEntryType::Directory) if index + 1 == prefixes.len() => {
                    update_directory_exists = true;
                }
                Ok(RomFsEntryType::Directory) => {}
                Err(error) if is_missing_romfs_entry(&error) => {}
                Err(error) => return Err(error),
            }
        }
        let base = self.retained_base_package.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?;
        if !update_directory_exists {
            return read_romfs_directory_from_package_source(
                base, base_content_id, prod_keys_contents, title_keys_contents,
                filesystem_index, path,
            );
        }

        let update_entries = read_romfs_directory_from_package_source(
            update, update_content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        )?;
        let base_entries = match read_romfs_entry_type_from_package_source(
            base, base_content_id, prod_keys_contents, title_keys_contents,
            filesystem_index, path,
        ) {
            Ok(RomFsEntryType::Directory) => read_romfs_directory_from_package_source(
                base, base_content_id, prod_keys_contents, title_keys_contents,
                filesystem_index, path,
            )?,
            Ok(RomFsEntryType::File) => Vec::new(),
            Err(error) if is_missing_romfs_entry(&error) => Vec::new(),
            Err(error) => return Err(error),
        };
        merge_romfs_directory_entries(base_entries, update_entries)
    }

    /// Reconcile and load a selected program from PFS0, then publish its
    /// authenticated main thread in a process-owned address space.
    ///
    /// cnmt must originate from load_verified_cnmt_from_nca_pfs0; production
    /// callers cannot construct a VerifiedCnmt from arbitrary raw fields.
    /// package must remain stable for the duration of this call. Key bytes are
    /// borrowed only during loading and are not retained by the runtime.
    #[allow(clippy::too_many_arguments)]
    pub fn load_from_verified_package(
        package: &Pfs0Archive<'_>,
        cnmt: &VerifiedCnmt,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        config.validate()?;

        // Reconcile every CNMT row against the immutable outer PFS0 metadata
        // before opening the selected program NCA.
        let catalog: VerifiedPackageCatalog =
            reconcile_verified_cnmt_with_pfs0(package, cnmt)?;

        let pool_plan = GuestMemoryPoolPlan::calculate(
            config.guest_memory_budget_bytes,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        )?;
        let mut memory_pools = GuestMemoryPools::try_new(pool_plan)?;
        // A title owns one logical Switch 1 4 GiB guest DRAM allocator.
        // Host-backed GuestMemory pages commit lazily into its Application pool.
        let horizon_physical_memory = HorizonPhysicalMemory::switch1_retail_4gb_default()
            .map_err(|_| AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .into_shared()
            .map_err(|_| AuthenticatedTitleRuntimeError::Memory(MemoryError::AllocationFailure))?;
        memory_pools.attach_horizon_physical_memory(horizon_physical_memory.clone(), 1)?;
        let memory = GuestMemory::new_with_pools_and_horizon_memory(
            pool_plan.application_gameplay_bytes,
            memory_pools.clone(),
            horizon_physical_memory,
            1,
        )?;
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let token = coordinator.create_process(memory)?;

        // Performs program-record selection, streamed CNMT hash comparison,
        // authenticated NCA Sign1 and section integrity, NPDM ACID and NCA
        // Sign2 validation, NSO/MOD0 loading, relative relocations, and
        // transactional guest-memory mapping.
        let loaded_program = coordinator.load_authenticated_program_nso_for_process(
            &token,
            package,
            cnmt,
            &catalog,
            prod_keys_contents,
            title_keys_contents,
            config.program_id_offset,
            config.filesystem_index,
            &config.npdm_entry_name,
            &config.nso_entry_name,
            config.module_base,
        )?;

        Self::publish_loaded_program(
            coordinator, token, loaded_program, &config, Some(memory_pools),
        )
    }

    #[cfg(test)]
    pub(crate) fn publish_loaded_program_for_tests(
        coordinator: GuestProcessSessionCoordinator,
        token: GuestProcessToken,
        loaded_program: LoadedAuthenticatedProgramNso,
        config: &AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        Self::publish_loaded_program(coordinator, token, loaded_program, config, None)
    }

    fn publish_loaded_program(
        mut coordinator: GuestProcessSessionCoordinator,
        token: GuestProcessToken,
        loaded_program: LoadedAuthenticatedProgramNso,
        config: &AuthenticatedTitleRuntimeConfig,
        memory_pools: Option<GuestMemoryPools>,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        let expected_program_id = loaded_program.npdm.program_id();
        let thread_policy = AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &loaded_program.npdm,
            expected_program_id,
        )?;

        let mut dispatcher = GuestSvcDispatcher::new();
        if !register_core_guest_svc_handlers(&mut dispatcher) {
            return Err(AuthenticatedTitleRuntimeError::ServiceRegistrationFailed);
        }

        // Stack mapping, NPDM main-thread policy, resource allocation and
        // scheduler admission are one rollback-aware coordinator operation.
        coordinator.initialize_loaded_program_main_thread_with_owned_stack(
            &token,
            &loaded_program,
            expected_program_id,
            config.main_stack_base,
            config.main_stack_size,
        )?;

        Ok(Self {
            coordinator,
            token,
            loaded_program,
            thread_policy,
            dispatcher,
            guest_graphics_shader_cache: std::collections::HashMap::new(),
            memory_pools,
            resolved_content_set: None,
            retained_base_package: None,
            retained_update_packages: Vec::new(),
            retained_add_on_packages: Vec::new(),
            authenticated_fsp_backend: None,
            authenticated_add_on_content_indices: Vec::new(),
            authenticated_add_on_fsp_backends: Vec::new(),
            released: false,
        })
    }

    /// Returns the authenticated content relationship used for this title.
    /// Add-on entries are validated and retained as metadata descriptors; this
    /// does not make their files available to guest Horizon file-system services.
    pub fn resolved_content_set(&self) -> Option<&ResolvedTitleContentSet> {
        self.resolved_content_set.as_ref()
    }

    /// Execute one bounded guest CPU slice with authenticated CreateThread
    /// policy, process/thread SVCs and synchronization services.
    pub fn run_next_slice(
        &mut self,
        instruction_budget: u64,
        entropy: &mut dyn GuestThreadEntropySource,
    ) -> Result<GuestSchedulerStep, AuthenticatedTitleRuntimeError> {
        self.run_next_slice_with_hid_input(
            instruction_budget,
            entropy,
            &HidInputSnapshot::default(),
        )
    }

    pub fn run_next_slice_with_hid_input(
        &mut self,
        instruction_budget: u64,
        entropy: &mut dyn GuestThreadEntropySource,
        input_snapshot: &HidInputSnapshot,
    ) -> Result<GuestSchedulerStep, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.run_next_slice_with_thread_sync_and_ipc_services(
            &self.token,
            instruction_budget,
            &self.dispatcher,
            self.thread_policy,
            entropy,
            input_snapshot,
        )?)
    }

    pub fn process_state(
        &self,
    ) -> Result<GuestProcessState, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.session_state(&self.token)?)
    }

    pub fn thread_resources(
        &self,
    ) -> Result<GuestThreadResourceSnapshot, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.thread_resource_snapshot(&self.token)?)
    }

    /// Return a snapshot of the title's Application/Applet/System pool ledger.
    pub fn memory_pool_snapshot(
        &self,
    ) -> Result<GuestMemoryPoolSnapshot, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .snapshot())
    }

    /// Reduce the future Applet allocation limit without invalidating live leases.
    pub fn apply_memory_pool_low_memory_pressure(
        &self,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .apply_low_memory_pressure()?;
        Ok(())
    }

    pub fn restore_memory_pool_applet_limit(&self) {
        if let Some(pools) = &self.memory_pools {
            pools.restore_applet_gameplay_limit();
        }
    }

    pub fn allocate_applet_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .allocate_applet_buffer(bytes)?)
    }

    pub fn allocate_system_mod_asset_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .allocate_system_mod_asset_buffer(bytes)?)
    }

    pub fn borrow_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .borrow_system_temporary(bytes)?)
    }

    pub fn reserve_system_temporary(
        &self,
        bytes: u64,
    ) -> Result<PoolReservation, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .reserve_system_temporary(bytes)?)
    }

    pub fn borrow_application_emergency(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .borrow_application_emergency(bytes)?)
    }

    pub fn allocate_fatal_crash_buffer(
        &self,
        bytes: u64,
    ) -> Result<PoolBuffer, AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        Ok(self.memory_pools.as_ref()
            .ok_or(AuthenticatedTitleRuntimeError::InvalidConfiguration)?
            .allocate_fatal_crash_buffer(bytes)?)
    }

    /// Release cached, unmapped host backing pages. Active guest mappings,
    /// process state and Vulkan submission ownership are not modified.
    pub fn trim_cached_guest_memory(
        &mut self,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.trim_cached_guest_memory(&self.token)?)
    }

    /// Update the live backing ceiling from a fresh host memory observation.
    /// Returns (previous ceiling, applied ceiling, committed bytes).
    pub fn set_guest_memory_backing_budget(
        &mut self,
        requested_bytes: u64,
    ) -> Result<(u64, u64, u64), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        // The guest's lazy Application pages and all Applet/System buffers share
        // this same dynamic CPU-side ceiling. A reduction below current use is
        // accepted without invalidating live leases; it only blocks new reserves.
        if let Some(pools) = &self.memory_pools {
            match pools.set_backing_budget_limit(requested_bytes) {
                Ok(()) | Err(GuestMemoryPoolError::PoolExhausted) => {}
                Err(error) => return Err(AuthenticatedTitleRuntimeError::MemoryPools(error)),
            }
        }
        Ok(self.coordinator.set_guest_memory_backing_budget(
            &self.token, requested_bytes,
        )?)
    }

    /// Read a readable range from this authenticated title's process-owned
    /// guest address space and return the exact region write revision captured
    /// with the bytes. The coordinator serializes this against CPU execution.
    pub fn read_guest_memory_with_revision(
        &self,
        guest_address: u64,
        output: &mut [u8],
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.read_guest_memory_with_revision(
            &self.token, guest_address, output,
        )?)
    }

    /// Query a readable guest range's revision without copying its contents.
    pub fn guest_memory_is_uncached(
        &self,
        guest_address: u64,
        length: usize,
    ) -> Result<bool, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_memory_is_uncached(
            &self.token, guest_address, length,
        )?)
    }

    pub fn guest_memory_revision(
        &self,
        guest_address: u64,
        length: usize,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_memory_revision(
            &self.token, guest_address, length,
        )?)
    }

    /// Configure one GPU VA region owned by this exact authenticated title.
    pub fn add_gpu_va_region(
        &mut self,
        base: u64,
        page_size: u32,
        page_count: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.add_guest_gpu_va_region(
            &self.token, base, page_size, page_count,
        )?;
        Ok(())
    }

    pub fn add_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.add_guest_gpu_va_regions(&self.token, regions)?;
        Ok(())
    }

    pub fn reserve_gpu_va(
        &self,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.reserve_guest_gpu_va(
            &self.token, pages, page_size, alignment,
        )?)
    }

    pub fn reserve_gpu_va_at(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.reserve_guest_gpu_va_at(
            &self.token, gpu_va, pages, page_size,
        )?)
    }

    pub fn guest_gpu_va_reservation_contains(
        &self,
        gpu_va: u64,
        byte_len: u64,
        page_size: u32,
    ) -> Result<bool, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_gpu_va_reservation_contains(
            &self.token, gpu_va, byte_len, page_size,
        )?)
    }

    pub fn free_gpu_va(
        &self,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.free_guest_gpu_va(&self.token, gpu_va, pages, page_size)?;
        Ok(())
    }

    pub fn free_gpu_va_batch(
        &mut self,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.free_guest_gpu_va_batch(&mut self.token, spaces)?;
        Ok(())
    }

    pub fn remove_gpu_va_regions(
        &mut self,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.remove_guest_gpu_va_regions(&mut self.token, regions)?;
        Ok(())
    }

    pub fn register_gpu_memory(
        &mut self,
        memory_handle: u32,
        guest_cpu_base: u64,
        byte_len: u64,
        access: ResourceAccess,
    ) -> Result<GuestGpuMemoryObjectIdentity, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.register_guest_gpu_memory(
            &self.token, memory_handle, guest_cpu_base, byte_len, access,
        )?)
    }

    pub fn map_gpu_buffer(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.map_guest_gpu_buffer(
            &self.token, identity, buffer_offset, mapping_size, gpu_va,
        )?;
        Ok(())
    }

    pub fn unmap_gpu_buffer(
        &mut self,
        gpu_va: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.unmap_guest_gpu_buffer(&self.token, gpu_va)?;
        Ok(())
    }

    pub fn unregister_gpu_memory(
        &mut self,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.unregister_guest_gpu_memory(&self.token, identity)?;
        Ok(())
    }

    /// Resolve a Maxwell guest GPU VA into this title's GuestMemory and copy
    /// bytes with the revision captured under the title process's own owner.
    pub fn read_guest_gpu_memory_with_revision(
        &self,
        guest_gpu_va: u64,
        output: &mut [u8],
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.read_guest_gpu_memory_with_revision(
            &self.token, guest_gpu_va, output,
        )?)
    }

    /// Return one exact title GPU mapping's maximum contiguous readable range.
    /// This length is never accepted as shader length; the GM20B reader stops
    /// at a verified unconditional EXIT within the returned bound.
    pub fn guest_gpu_memory_readable_contiguous_extent(
        &self,
        guest_gpu_va: u64,
    ) -> Result<(GuestGpuBufferIdentity, u64), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_gpu_memory_readable_contiguous_extent(
            &self.token, guest_gpu_va,
        )?)
    }

    pub fn guest_gpu_memory_revision(
        &self,
        guest_gpu_va: u64,
        byte_len: usize,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_gpu_memory_revision(
            &self.token, guest_gpu_va, byte_len,
        )?)
    }

    pub fn guest_gpu_memory_identity_and_revision(
        &self,
        guest_gpu_va: u64,
        byte_len: usize,
    ) -> Result<(crate::guest_gpu_memory_map::GuestGpuBufferIdentity, u64), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_gpu_memory_identity_and_revision(
            &self.token, guest_gpu_va, byte_len,
        )?)
    }

    pub fn read_guest_gpu_memory_with_expected_identity(
        &self,
        guest_gpu_va: u64,
        expected: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.read_guest_gpu_memory_with_expected_identity(
            &self.token, guest_gpu_va, expected, output,
        )?)
    }

    /// Open one NvDrv device in this authenticated title's process-owned
    /// descriptor namespace. Guest HIPC and the Android ABI share this table.
    pub fn nvdrv_open(
        &mut self,
        device: NvDrvDevice,
    ) -> Result<u32, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.nvdrv_open(&self.token, device)?)
    }

    pub fn nvdrv_ioctl(
        &mut self,
        fd: u32,
        command: u32,
        input: &[u8],
    ) -> Result<NvDrvReply, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.nvdrv_ioctl(&self.token, fd, command, input)?)
    }

    pub fn nvdrv_ioctl2(
        &mut self,
        fd: u32,
        command: u32,
        input: &[u8],
        inline_input: &[u8],
    ) -> Result<NvDrvReply, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        if input.len() != 24 || inline_input.is_empty()
            || inline_input.len() > MAX_NVHOST_GPFIFO_INLINE_BYTES
        {
            return Err(AuthenticatedTitleRuntimeError::NvDrv(NvDrvError::InvalidInputLength));
        }
        Ok(self.coordinator.nvdrv_ioctl2(
            &self.token, fd, command, input, inline_input,
        )?)
    }

    pub fn nvdrv_close(
        &mut self,
        fd: u32,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.nvdrv_close(&self.token, fd)?;
        Ok(())
    }

    /// Decode a guest FIFO_DMA submission into the process-owned Maxwell
    /// method/draw/render state and return the ordered method writes for later
    /// GPU-method and shader-launch decoding.
    pub fn process_maxwell_pushbuffer<'a>(
        &'a mut self,
        words: &[u32],
    ) -> Result<MaxwellCommandBatch<'a>, AuthenticatedTitleRuntimeError> {
        self.process_maxwell_pushbuffer_segments(&[words])
    }

    pub fn process_maxwell_pushbuffer_segments<'a>(
        &'a mut self,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandBatch<'a>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.process_maxwell_pushbuffer_segments(&self.token, segments)?)
    }

    /// Read the current process-owned command state without exposing mutation.
    pub fn maxwell_command_processor_state(
        &self,
    ) -> Result<&MaxwellCommandProcessorState, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.maxwell_command_processor_state(&self.token)?)
    }

    /// Drain the guest draw events produced by completed NvDrv/GPFIFO decoding.
    /// The downstream Vulkan executor must retain the associated guest
    /// allocation identities until its real submission fence completes.
    pub fn take_maxwell_draw_events(
        &mut self,
    ) -> Result<Vec<MaxwellDrawEvent>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.take_maxwell_draw_events(&self.token)?)
    }

    /// Read one guest shader image using a caller-supplied exact byte extent.
    /// The extent must come from validated NVN/program metadata; register
    /// NumRegisters is never used as a proxy for shader length.
    pub fn read_maxwell_guest_shader_program(
        &self,
        subchannel: u8,
        stage_slot: u8,
        exact_program_byte_len: usize,
    ) -> Result<
        GuestMaxwellShaderProgramImage,
        GuestMaxwellShaderImageError<AuthenticatedTitleRuntimeError>,
    > {
        if self.released {
            return Err(GuestMaxwellShaderImageError::ProcessState);
        }
        if subchannel >= 8 {
            return Err(GuestMaxwellShaderImageError::InvalidSubchannel);
        }
        let shader_state = self.maxwell_command_processor_state()
            .map_err(|_| GuestMaxwellShaderImageError::ProcessState)?
            .shader_state();
        let subchannel_state = shader_state.subchannels
            .get(usize::from(subchannel))
            .ok_or(GuestMaxwellShaderImageError::InvalidSubchannel)?;
        read_guest_maxwell_shader_program(
            subchannel_state,
            stage_slot,
            exact_program_byte_len,
            self,
        )
    }

    /// Atomically convert every pending guest draw event into a validated
    /// Vulkan input/resource description. The event queue is drained only
    /// after the entire batch succeeds; a bad draw cannot discard earlier
    /// pending work. Vulkan objects and actual queue submission are handled by
    /// the downstream renderer.
    pub fn build_pending_maxwell_vulkan_draw_descriptions(
        &mut self,
    ) -> Result<
        Vec<MaxwellVulkanDrawDescription>,
        MaxwellVulkanDrawDescriptionError<AuthenticatedTitleRuntimeError>,
    > {
        if self.released {
            return Err(MaxwellVulkanDrawDescriptionError::GuestMemory(
                AuthenticatedTitleRuntimeError::Released,
            ));
        }
        let events = self.maxwell_command_processor_state()
            .map_err(MaxwellVulkanDrawDescriptionError::GuestMemory)?
            .draw_events();
        let mut candidate = Vec::new();
        candidate.try_reserve_exact(events.len())
            .map_err(|_| MaxwellVulkanDrawDescriptionError::AllocationFailure)?;
        for event in events {
            candidate.push(
                build_maxwell_vulkan_draw_description(event, self)?
            );
        }
        if !candidate.is_empty() {
            self.coordinator.take_maxwell_draw_events(&self.token)
                .map_err(|_| MaxwellVulkanDrawDescriptionError::ProcessState)?;
        }
        Ok(candidate)
    }

    fn append_guest_constant_buffer_uploads(
        &self,
        plan: &mut crate::maxwell_vulkan_graphics_pipeline::VulkanDrawCommandPlan,
        shader_state: &crate::maxwell_shader_state::MaxwellShaderSubchannelState,
        pair: &CompiledGuestGraphicsShaderPair,
        limits: &GraphicsDeviceLimits,
    ) -> Result<(), PendingDrawStageError> {
        if pair.constant_buffers.is_empty() {
            return Ok(());
        }

        plan.constant_buffer_uploads
            .try_reserve_exact(pair.constant_buffers.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        let bank_count = u32::from(crate::maxwell_gm20b_graphics::MAXWELL_CBUF_BANKS);
        let fragment_base = bank_count;
        let maximum_binding = bank_count
            .checked_mul(2)
            .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
        if pair.constant_buffers.len() > limits.max_descriptor_set_uniform_buffers as usize {
            return Err(PendingDrawStageError::UnsupportedGuestShaderResources);
        }
        let mut stage_counts = [0u32; 2];

        for (&descriptor_binding, &minimum_bytes) in &pair.constant_buffers {
            let (stage_index, bank_index) = if descriptor_binding < fragment_base {
                (0usize, descriptor_binding)
            } else if descriptor_binding < maximum_binding {
                (4usize, descriptor_binding - fragment_base)
            } else {
                return Err(PendingDrawStageError::UnsupportedGuestShaderResources);
            };
            stage_counts[if stage_index == 0 { 0 } else { 1 }] = stage_counts[if stage_index == 0 { 0 } else { 1 }]
                .checked_add(1)
                .ok_or(PendingDrawStageError::UnsupportedGuestShaderResources)?;
            if stage_counts[if stage_index == 0 { 0 } else { 1 }]
                > limits.max_per_stage_descriptor_uniform_buffers
            {
                return Err(PendingDrawStageError::UnsupportedGuestShaderResources);
            }
            let bank = shader_state.bound_constant_buffers[stage_index]
                .get(usize::try_from(bank_index).map_err(|_| PendingDrawStageError::UnsupportedGuestShaderResources)?)
                .copied()
                .ok_or(PendingDrawStageError::UnsupportedGuestShaderResources)?;

            if !bank.usable()
                || minimum_bytes == 0
                || u64::from(bank.size) < minimum_bytes
                || minimum_bytes > u64::from(limits.max_uniform_buffer_range)
                || minimum_bytes > MAX_GRAPHICS_DRAW_UPLOAD_BYTES
            {
                return Err(PendingDrawStageError::UnsupportedGuestShaderResources);
            }

            let byte_len = usize::try_from(minimum_bytes)
                .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let (identity, content_revision) = self
                .guest_gpu_memory_identity_and_revision(bank.address, byte_len)
                .map_err(PendingDrawStageError::Runtime)?;

            let staging_offset = align_up_u64(
                plan.total_staging_bytes,
                DRAW_STAGING_ALIGNMENT_BYTES,
            )
            .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let next_total = staging_offset
                .checked_add(minimum_bytes)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            if next_total > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(PendingDrawStageError::Plan(VulkanGraphicsPlanError::UploadBudgetExceeded));
            }

            plan.constant_buffer_uploads.push(
                crate::maxwell_vulkan_graphics_pipeline::GuestBufferUploadSpec {
                    binding_id: None,
                    descriptor_binding: Some(descriptor_binding),
                    gpu_address: bank.address,
                    byte_len: minimum_bytes,
                    staging_offset,
                    identity,
                    content_revision,
                },
            );
            plan.total_staging_bytes = next_total;
        }
        Ok(())
    }

    fn guest_graphics_shader_pair_for_draw(
        &self,
        event: &MaxwellDrawEvent,
    ) -> Result<
        Option<(GuestGraphicsShaderCacheKey, std::sync::Arc<CompiledGuestGraphicsShaderPair>)>,
        PendingDrawStageError,
    > {
        let mut vertex_a_slot = None;
        let mut vertex_b_slot = None;
        let mut fragment_slot = None;
        let mut any_graphics_stage = false;
        for (slot, binding) in event.shader_state.stages.iter().enumerate() {
            if !binding.enabled() {
                continue;
            }
            any_graphics_stage = true;
            let slot = u8::try_from(slot)
                .map_err(|_| PendingDrawStageError::GuestShaderStageConfiguration)?;
            match binding.stage_id() {
                0 if vertex_a_slot.replace(slot).is_none() => {}
                1 if vertex_b_slot.replace(slot).is_none() => {}
                5 if fragment_slot.replace(slot).is_none() => {}
                _ => return Err(PendingDrawStageError::GuestShaderStageConfiguration),
            }
        }
        if !any_graphics_stage {
            return Ok(None);
        }
        if (vertex_a_slot.is_none() && vertex_b_slot.is_none()) || fragment_slot.is_none() {
            return Err(PendingDrawStageError::GuestShaderStageConfiguration);
        }

        let vertex_a = vertex_a_slot.map(|slot| {
            read_guest_maxwell_shader_program_to_exit(&event.shader_state, slot, self)
                .map_err(PendingDrawStageError::GuestShaderImage)
        }).transpose()?;
        let vertex_b = vertex_b_slot.map(|slot| {
            read_guest_maxwell_shader_program_to_exit(&event.shader_state, slot, self)
                .map_err(PendingDrawStageError::GuestShaderImage)
        }).transpose()?;
        let fragment = read_guest_maxwell_shader_program_to_exit(
            &event.shader_state,
            fragment_slot.ok_or(PendingDrawStageError::GuestShaderStageConfiguration)?,
            self,
        ).map_err(PendingDrawStageError::GuestShaderImage)?;

        let stage_key = |image: &GuestMaxwellShaderProgramImage| {
            GuestGraphicsShaderStageCacheKey {
                slot: image.stage_slot,
                memory_handle: image.identity.memory_handle,
                generation: image.identity.allocation_generation,
                offset: image.identity.allocation_offset,
                revision: image.content_revision,
            }
        };
        let key = GuestGraphicsShaderCacheKey {
            vertex_a: vertex_a.as_ref().map(stage_key),
            vertex_b: vertex_b.as_ref().map(stage_key),
            fragment: stage_key(&fragment),
        };
        if let Some(cached) = self.guest_graphics_shader_cache.get(&key) {
            return Ok(Some((key, std::sync::Arc::clone(cached))));
        }

        let compiled = match (vertex_a.as_ref(), vertex_b.as_ref()) {
            (Some(a), Some(b)) => {
                let composed = compose_gm20b_vertex_a_b_program(&a.image, &b.image)
                    .map_err(PendingDrawStageError::GuestVertexProgramComposition)?;
                CompiledGuestGraphicsShaderPair::from_gm20b_programs(
                    &composed,
                    &fragment.image,
                )
            }
            (Some(a), None) => CompiledGuestGraphicsShaderPair::from_gm20b_programs(
                &a.image,
                &fragment.image,
            ),
            (None, Some(b)) => CompiledGuestGraphicsShaderPair::from_gm20b_programs(
                &b.image,
                &fragment.image,
            ),
            (None, None) => return Err(PendingDrawStageError::GuestShaderStageConfiguration),
        }.map_err(PendingDrawStageError::GuestShaderTranslation)?;
        Ok(Some((key, std::sync::Arc::new(compiled))))
    }

    /// Atomically validate, plan, and stage every pending Maxwell draw event
    /// directly from this title's process-owned `GuestMemory`, capturing the
    /// queued `nvdrv` submission IDs so the Vulkan backend advances syncpoints
    /// ONLY after real GPU fence completion.
    ///
    /// On any validation, limit, memory-identity, revision, or budget error,
    /// pending draw events and submission IDs remain untouched and no syncpoint
    /// is advanced.
    pub fn drain_and_stage_pending_maxwell_draws(
        &mut self,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatch>, PendingDrawStageError> {
        if self.released {
            return Err(PendingDrawStageError::Runtime(
                AuthenticatedTitleRuntimeError::Released,
            ));
        }
        let events = self
            .maxwell_command_processor_state()
            .map_err(PendingDrawStageError::Runtime)?
            .draw_events();
        let pending_count = self
            .coordinator
            .pending_gpu_submission_count(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;
        if events.is_empty() && pending_count == 0 {
            return Ok(None);
        }

        let mut plans = Vec::new();
        plans
            .try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut shader_pairs = Vec::new();
        shader_pairs
            .try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut render_state_snapshots = Vec::new();
        render_state_snapshots.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut offsets = Vec::new();
        offsets
            .try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut shader_cache_updates = Vec::new();
        shader_cache_updates
            .try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut total_bytes = 0u64;

        for event in events {
            let description = build_maxwell_vulkan_draw_description(event, self)
                .map_err(PendingDrawStageError::DrawDescription)?;
            let mut plan = build_vulkan_draw_command_plan(&description, limits)
                .map_err(PendingDrawStageError::Plan)?;

            let guest_shaders = self.guest_graphics_shader_pair_for_draw(event)?;
            if let Some((key, pair)) = guest_shaders.as_ref() {
                self.append_guest_constant_buffer_uploads(
                    &mut plan,
                    &description.shader_state,
                    pair,
                    limits,
                )?;
                shader_cache_updates.push((*key, std::sync::Arc::clone(pair)));
            }
            shader_pairs.push(guest_shaders.map(|(_, pair)| pair));
            render_state_snapshots.push(event.render_state);

            let aligned_offset = align_up_u64(total_bytes, DRAW_STAGING_ALIGNMENT_BYTES)
                .ok_or(PendingDrawStageError::Plan(
                    VulkanGraphicsPlanError::ArithmeticOverflow,
                ))?;
            let next_total = aligned_offset
                .checked_add(plan.total_staging_bytes)
                .ok_or(PendingDrawStageError::Plan(
                    VulkanGraphicsPlanError::ArithmeticOverflow,
                ))?;
            if next_total > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(PendingDrawStageError::Plan(
                    VulkanGraphicsPlanError::UploadBudgetExceeded,
                ));
            }
            offsets.push(aligned_offset);
            plans.push(plan);
            total_bytes = next_total;
        }

        let total_usize = usize::try_from(total_bytes)
            .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
        let mut staging_bytes = Vec::new();
        staging_bytes
            .try_reserve_exact(total_usize)
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        staging_bytes.resize(total_usize, 0);

        let mut staged_draws = Vec::new();
        staged_draws
            .try_reserve_exact(plans.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        for (((plan, upload_offset), guest_shaders), render_state_snapshot) in plans
            .into_iter()
            .zip(offsets.into_iter())
            .zip(shader_pairs.into_iter())
            .zip(render_state_snapshots.into_iter())
        {
            let start = usize::try_from(upload_offset)
                .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let len = usize::try_from(plan.total_staging_bytes)
                .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let end = start.checked_add(len)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let destination = staging_bytes.get_mut(start..end)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::StagingBufferTooSmall))?;
            stage_draw_buffers(&plan, self, destination)
                .map_err(PendingDrawStageError::Plan)?;
            staged_draws.push(StagedGraphicsDraw {
                plan,
                upload_offset,
                render_state_snapshot,
                guest_shaders,
            });
        }

        // Reserve every possible new cache entry before publishing any pair.
        // HashMap insertion is then allocation-free and the batch remains
        // all-or-nothing if host metadata allocation fails.
        self.guest_graphics_shader_cache.try_reserve(shader_cache_updates.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        // All descriptions, shader programs, staging ranges and guest-memory
        // revisions have been validated before either pending queue is consumed.
        let _ = self.coordinator
            .take_maxwell_draw_events(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;
        let submission_ids = self.coordinator
            .take_pending_gpu_submission_ids(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;

        // No fallible operation remains after queue transfer. Cache publication
        // is now allocation-free because capacity was reserved above.
        for (key, pair) in shader_cache_updates {
            if self.guest_graphics_shader_cache.len() >= MAX_GUEST_GRAPHICS_SHADER_CACHE_ENTRIES
                && !self.guest_graphics_shader_cache.contains_key(&key)
            {
                if let Some(oldest) = self.guest_graphics_shader_cache.keys().min().copied() {
                    self.guest_graphics_shader_cache.remove(&oldest);
                }
            }
            self.guest_graphics_shader_cache.insert(key, pair);
        }

        Ok(Some(PendingGpuDrawBatch {
            batch: StagedGraphicsDrawBatch {
                draws: staged_draws,
                staging_bytes,
            },
            submission_ids,
        }))
    }

    pub fn nvdrv_syncpoint_read(
        &self,
        id: u32,
    ) -> Result<u32, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.nvdrv_syncpoint_read(&self.token, id)?)
    }

    pub fn nvdrv_syncpoint_read_max(
        &self,
        id: u32,
    ) -> Result<u32, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.nvdrv_syncpoint_read_max(&self.token, id)?)
    }

    pub fn pending_gpu_submission_count(
        &self,
    ) -> Result<usize, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.pending_gpu_submission_count(&self.token)?)
    }

    /// Retain committed guest physical pages for one decoded NvDrv
    /// submission. The process coordinator captures all currently mapped GPU
    /// resource ranges before the submission is made visible to the renderer.
    pub fn retain_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.retain_gpu_submission(&self.token, submission_id)?;
        Ok(())
    }

    /// Retire page pins after a confirmed Vulkan fence or device-idle result.
    /// Idempotence allows the NvDrv syncpoint acknowledgement to be retried.
    pub fn retire_gpu_submission(
        &mut self,
        submission_id: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.retire_gpu_submission(&self.token, submission_id)?;
        Ok(())
    }

    /// Retire `submission_ids` and advance their `nvhost` syncpoints after
    /// the real Vulkan executor confirms GPU completion.
    pub fn complete_gpu_submissions(
        &mut self,
        submission_ids: &[u64],
    ) -> Result<Vec<NvHostFence>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let mut completed = Vec::new();
        for &id in submission_ids {
            completed.extend(self.coordinator.complete_gpu_submission(&self.token, id)?);
        }
        Ok(completed)
    }

    /// Cancel `submission_ids` without advancing syncpoint `min_value`.
    pub fn fail_gpu_submissions(
        &mut self,
        submission_ids: &[u64],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        for &id in submission_ids {
            let _ = self.coordinator.fail_gpu_submission(&self.token, id)?;
        }
        Ok(())
    }

    /// Publish Maxwell shader state supplied by the guest GPU command decoder.
    /// CPU AArch64 thread state is intentionally not converted into shader GPRs.
    pub fn create_maxwell_shader_execution_context(
        &mut self,
        input: MaxwellShaderExecutionContextInput<'_>,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.create_maxwell_shader_execution_context(
            &self.token,
            input,
        )?)
    }

    /// Access only while shader code and all bound resource mappings remain
    /// generation/revision identical to the captured launch snapshot.
    pub fn maxwell_shader_execution_context(
        &self,
        context_id: u64,
    ) -> Result<&MaxwellShaderExecutionContext, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.maxwell_shader_execution_context(
            &self.token,
            context_id,
        )?)
    }

    /// Store the completed GPU result back into the same process-owned
    /// Maxwell GPR snapshot after source-generation validation.
    pub fn update_maxwell_shader_execution_context_gprs(
        &mut self,
        context_id: u64,
        updated_gprs: &[u32],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.update_maxwell_shader_execution_context_gprs(
            &self.token,
            context_id,
            updated_gprs,
        )?;
        Ok(())
    }

    pub fn remove_maxwell_shader_execution_context(
        &mut self,
        context_id: u64,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.remove_maxwell_shader_execution_context(
            &self.token,
            context_id,
        )?;
        Ok(())
    }

    pub fn program_id(&self) -> u64 {
        self.loaded_program.npdm.program_id()
    }

    pub fn entry_point(&self) -> u64 {
        self.loaded_program.module.text_address
    }

    pub fn loaded_module(&self) -> &crate::nso_loader::LoadedNsoModule {
        &self.loaded_program.module
    }

    /// Release only after the scheduler reaches Stopped or Faulted and the
    /// coordinator has reconciled terminal thread and TLS resources.
    pub fn release_terminal(
        &mut self,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Ok(());
        }
        let state = self.coordinator.session_state(&self.token)?;
        if !matches!(state, GuestProcessState::Stopped | GuestProcessState::Faulted) {
            return Err(AuthenticatedTitleRuntimeError::Process(
                GuestProcessCoordinatorError::ProcessNotTerminal,
            ));
        }
        self.coordinator.release_process(&mut self.token)?;
        self.guest_graphics_shader_cache.clear();
        self.authenticated_fsp_backend = None;
        self.authenticated_add_on_content_indices.clear();
        self.authenticated_add_on_fsp_backends.clear();
        self.retained_base_package = None;
        self.retained_update_packages.clear();
        self.retained_add_on_packages.clear();
        self.released = true;
        Ok(())
    }

    /// Normal app-close path. A synchronous CPU slice cannot be interrupted;
    /// after it returns, a Ready title is stopped before its memory is freed.
    pub fn stop_and_release(
        &mut self,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Ok(());
        }
        match self.coordinator.session_state(&self.token)? {
            GuestProcessState::Ready => {
                self.coordinator.with_process_mut(
                    &self.token,
                    |session, _, _| {
                        session.request_stop()
                            .map_err(GuestProcessCoordinatorError::Process)
                    },
                )??;
            }
            GuestProcessState::Stopped | GuestProcessState::Faulted => {}
            _ => {
                return Err(AuthenticatedTitleRuntimeError::Process(
                    GuestProcessCoordinatorError::ProcessNotTerminal,
                ));
            }
        }
        self.release_terminal()
    }

    pub fn abi_self_check() -> bool {
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES >= DEFAULT_MAIN_STACK_SIZE as u64
            && DEFAULT_PROGRAM_MODULE_BASE % PAGE_SIZE as u64 == 0
            && DEFAULT_MAIN_STACK_BASE % PAGE_SIZE as u64 == 0
            && DEFAULT_MAIN_STACK_SIZE % PAGE_SIZE == 0
            && DEFAULT_NPDM_ENTRY_NAME == "main.npdm"
            && DEFAULT_NSO_ENTRY_NAME == "main"
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::guest_memory::Permissions;
    use crate::guest_process_coordinator::GUEST_MAIN_THREAD_ID;
    use crate::guest_scheduler::GuestSchedulerDisposition;
    use crate::guest_thread_create::GuestThreadEntropySource;
    use crate::npdm::{
        authenticate_npdm_with_trust_modulus_for_tests,
        signed_npdm_fixture_for_tests,
        test_npdm_trust_modulus_for_tests,
    };
    use crate::nso_loader::LoadedNsoModule;
    use crate::package::SliceSource;

    struct TestEntropy;
    impl GuestThreadEntropySource for TestEntropy {
        fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
            output.fill(0x5A);
            Ok(())
        }
    }

    pub(crate) fn authenticated_test_metadata() -> crate::npdm::AuthenticatedNpdmMetadata {
        let image = signed_npdm_fixture_for_tests();
        let modulus = test_npdm_trust_modulus_for_tests();
        authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0).unwrap()
    }

    fn initialized_runtime() -> AuthenticatedTitleRuntime {
        const NOP: u32 = 0xD503_201F;
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;
        let mut memory = GuestMemory::new(8 * 1024 * 1024).unwrap();
        let code = [NOP, SVC_EXIT_PROCESS]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let token = coordinator.create_process(memory).unwrap();
        let loaded = LoadedAuthenticatedProgramNso {
            module: LoadedNsoModule {
                module_base: 0x1000,
                image_size: PAGE_SIZE as u64,
                text_address: 0x1000,
                rodata_address: None,
                data_address: None,
                bss_address: None,
                mapped_segment_count: 1,
                mapped_bytes: PAGE_SIZE as u64,
            },
            npdm: authenticated_test_metadata(),
        };
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: 8 * 1024 * 1024,
            main_stack_base: 0x3000,
            main_stack_size: PAGE_SIZE,
            module_base: 0x1000,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        AuthenticatedTitleRuntime::publish_loaded_program(
            coordinator,
            token,
            loaded,
            &config,
            None,
        ).unwrap()
    }

    #[test]
    fn romfs_path_prefixes_are_normalized_and_traversal_is_rejected() {
        assert_eq!(
            romfs_path_prefixes("/romfs/control/control.nacp").unwrap(),
            vec![
                "romfs".to_owned(),
                "romfs/control".to_owned(),
                "romfs/control/control.nacp".to_owned(),
            ],
        );
        assert!(romfs_path_prefixes("/").unwrap().is_empty());
        assert!(matches!(
            romfs_path_prefixes("romfs/../main.npdm"),
            Err(AuthenticatedTitleRuntimeError::NcaFilesystem(
                NcaFilesystemOpenError::RomFs(RomFsError::InvalidPath)
            ))
        ));
    }

    #[test]
    fn update_directory_entries_replace_same_names_and_keep_new_entries() {
        let base = vec![
            RomFsDirectoryEntry {
                name: "common.nacp".to_owned(),
                entry_type: RomFsEntryType::File,
                file_size: 4,
            },
            RomFsDirectoryEntry {
                name: "base-only".to_owned(),
                entry_type: RomFsEntryType::Directory,
                file_size: 0,
            },
        ];
        let update = vec![
            RomFsDirectoryEntry {
                name: "common.nacp".to_owned(),
                entry_type: RomFsEntryType::File,
                file_size: 7,
            },
            RomFsDirectoryEntry {
                name: "update-only".to_owned(),
                entry_type: RomFsEntryType::File,
                file_size: 3,
            },
        ];
        let merged = merge_romfs_directory_entries(base, update).unwrap();
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].name, "base-only");
        assert_eq!(merged[1].name, "common.nacp");
        assert_eq!(merged[1].file_size, 7);
        assert_eq!(merged[2].name, "update-only");
    }

    #[test]
    fn authenticated_title_runtime_executes_and_releases_one_owned_process() {
        let mut runtime = initialized_runtime();
        assert_eq!(runtime.process_state().unwrap(), GuestProcessState::Ready);
        assert_eq!(runtime.thread_resources().unwrap().processor_slots_in_use, 1);
        assert_eq!(runtime.program_id(), 0x0100_0000_0000_1234);
        assert_eq!(runtime.entry_point(), 0x1000);
        assert_eq!(runtime.loaded_module().mapped_segment_count, 1);

        let mut entropy = TestEntropy;
        let step = runtime.run_next_slice(4, &mut entropy).unwrap();
        assert_eq!(step.disposition, GuestSchedulerDisposition::ProcessStopped);
        assert_eq!(runtime.process_state().unwrap(), GuestProcessState::Stopped);
        assert_eq!(runtime.thread_resources().unwrap().processor_slots_in_use, 0);

        runtime.release_terminal().unwrap();
        assert!(matches!(
            runtime.process_state(),
            Err(AuthenticatedTitleRuntimeError::Released)
        ));
        runtime.release_terminal().unwrap();
    }

    #[test]
    fn app_close_stops_ready_title_before_reclaiming_memory() {
        let mut runtime = initialized_runtime();
        assert_eq!(runtime.process_state().unwrap(), GuestProcessState::Ready);
        runtime.stop_and_release().unwrap();
        assert!(matches!(
            runtime.run_next_slice(1, &mut TestEntropy),
            Err(AuthenticatedTitleRuntimeError::Released)
        ));
    }

    #[test]
    fn refuses_release_while_guest_process_is_live() {
        let mut runtime = initialized_runtime();
        assert_eq!(
            runtime.release_terminal(),
            Err(AuthenticatedTitleRuntimeError::Process(
                GuestProcessCoordinatorError::ProcessNotTerminal
            ))
        );
        assert_eq!(runtime.process_state().unwrap(), GuestProcessState::Ready);
        runtime.stop_and_release().unwrap();
    }

    #[test]
    fn rejects_guest_memory_budget_above_global_four_gib_limit() {
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: MAXIMUM_GUEST_MEMORY_BUDGET_BYTES + PAGE_SIZE as u64,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        assert_eq!(
            config.validate(),
            Err(AuthenticatedTitleRuntimeError::InvalidConfiguration)
        );
    }

    #[test]
    fn package_source_path_requires_authenticated_metadata_before_title_runtime() {
        let name = b"readme.txt\0";
        let payload = b"none";
        let mut pfs0 = vec![0u8; 0x10 + 0x18 + name.len() + payload.len()];
        pfs0[..4].copy_from_slice(b"PFS0");
        pfs0[4..8].copy_from_slice(&1u32.to_le_bytes());
        pfs0[8..12].copy_from_slice(&(name.len() as u32).to_le_bytes());
        pfs0[0x10 + 8..0x10 + 16].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        pfs0[0x10 + 16..0x10 + 20].copy_from_slice(&0u32.to_le_bytes());
        let strings_start = 0x10 + 0x18;
        pfs0[strings_start..strings_start + name.len()].copy_from_slice(name);
        let payload_start = strings_start + name.len();
        pfs0[payload_start..].copy_from_slice(payload);
        let source = SliceSource::new(&pfs0);

        assert_eq!(
            AuthenticatedTitleRuntime::load_from_pfs0_source(
                &source,
                b"",
                None,
                AuthenticatedTitleRuntimeConfig::default(),
            )
            .err(),
            Some(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery(
                MetadataNcaDiscoveryError::NoNcaCandidates,
            ))
        );
    }

    #[test]
    fn rejects_bad_configuration_before_creating_address_space() {
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: 0,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        assert_eq!(
            config.validate(),
            Err(AuthenticatedTitleRuntimeError::InvalidConfiguration)
        );
    }

    #[test]
    fn retains_authenticated_main_thread_identity() {
        let runtime = initialized_runtime();
        assert!(runtime.thread_resources().unwrap().processor_slots_in_use >= 1);
        assert_eq!(GUEST_MAIN_THREAD_ID, 1);
        assert!(AuthenticatedTitleRuntime::abi_self_check());
    }

    #[test]
    fn end_to_end_nvdrv_gpfifo2_stages_guest_draws_and_retires_syncpoint_only_on_completion() {
        use crate::guest_memory::MEMORY_ATTRIBUTE_UNCACHED;
        use crate::maxwell_vulkan_graphics_pipeline::MaxwellBringupTriangleFixture;
        use crate::nvdrv::{
            NvResultCode, NVGPU_AS_FLAG_FIXED_OFFSET, NVGPU_AS_IOCTL_ALLOC_AS_EX,
            NVGPU_AS_IOCTL_BIND_CHANNEL, NVGPU_AS_IOCTL_MAP_BUFFER_EX,
            NVGPU_GPFIFO_ENTRY_PUSHBUFFER, NVGPU_GPFIFO_ENTRY_SIZE_SHIFT,
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
            NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, NVMAP_ALLOC_FLAG_READ_WRITE,
            NVMAP_ALLOC_FLAG_WAS_UNCACHED, NVMAP_IOC_ALLOC, NVMAP_IOC_CREATE,
        };
        use crate::nvhost_syncpoint::{
            NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET, NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT,
            NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT, NVHOST_IOCTL_CTRL_SYNCPT_READ,
            NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX, NVHOST_IOCTL_CTRL_SYNCPT_WAIT,
        };

        use crate::maxwell_gm20b_graphics::encode;
        use crate::maxwell_pushbuffer::{PACKET_IMMEDIATE, PACKET_INCREMENTING};
        use crate::maxwell_sph::{
            MaxwellSphHeader, SphInterpMode, ATTR_OFFSET_GENERIC_BASE,
            ATTR_OFFSET_POSITION_BASE, MAXWELL_COLOR_TARGET_COUNT,
            MAXWELL_GENERIC_ATTR_COUNT,
        };

        fn push_incrementing(words: &mut Vec<u32>, method: u16, values: &[u32]) {
            let header = (PACKET_INCREMENTING << 29)
                | ((values.len() as u32) << 16)
                | u32::from(method >> 2);
            words.push(header);
            words.extend_from_slice(values);
        }

        fn push_immediate(words: &mut Vec<u32>, method: u16, value: u32) {
            assert!(value <= 0x1fff);
            words.push(
                (PACKET_IMMEDIATE << 29)
                    | (value << 16)
                    | u32::from(method >> 2),
            );
        }

        let fixture = MaxwellBringupTriangleFixture::new();
        let push_cpu_va = 0x12_000u64;
        let vertex_cpu_va = 0x10_000u64;
        let index_cpu_va = 0x11_000u64;
        let ubo_cpu_va = 0x13_000u64;
        let shader_cpu_va = 0x14_000u64;
        let push_gpu_va = 0x22_0000u64;
        let ubo_gpu_va = 0x23_0000u64;
        let shader_gpu_va = 0x24_0000u64;

        // Build a real guest vertex/fragment pair whose reflected requirements
        // deliberately use the same Maxwell c1 bank with different byte ranges.
        let mut vertex_inputs = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vertex_inputs[0] = [true; 4];
        let vertex_header = MaxwellSphHeader::vertex_with_io(
            vertex_inputs,
            [true; 4],
            [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT],
        );
        let vertex_program = encode::pack_program(
            &vertex_header,
            &[
                encode::ald(0, ATTR_OFFSET_GENERIC_BASE, 4),
                encode::fmul_cbuf(0, 0, 1, 0x20),
                encode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                encode::exit_al(),
            ],
        );

        let mut fragment_outputs = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fragment_outputs[0] = [true; 4];
        let fragment_header = MaxwellSphHeader::pixel_with_io(
            [false; 4],
            [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT],
            fragment_outputs,
            false,
        );
        let fragment_program = encode::pack_program(
            &fragment_header,
            &[
                encode::mov_cbuf(0, 1, 0x40),
                encode::mov32i(1, 0.0_f32.to_bits()),
                encode::mov32i(2, 0.0_f32.to_bits()),
                encode::mov32i(3, 1.0_f32.to_bits()),
                encode::exit_al(),
            ],
        );

        let mut shader_page = vec![0u8; PAGE_SIZE];
        assert!(vertex_program.len() < 0x400);
        assert!(0x400 + fragment_program.len() <= shader_page.len());
        shader_page[..vertex_program.len()].copy_from_slice(&vertex_program);
        shader_page[0x400..0x400 + fragment_program.len()]
            .copy_from_slice(&fragment_program);

        let mut ubo_page = vec![0u8; PAGE_SIZE];
        for (index, byte) in ubo_page.iter_mut().enumerate() {
            *byte = (index as u8).wrapping_mul(13).wrapping_add(7);
        }

        // Insert the B197 shader and constant-buffer methods immediately before
        // the fixture's final draw trigger, preserving its validated vertex/index state.
        let mut pushbuffer_words = fixture.pushbuffer_words.clone();
        let draw_trigger_start = pushbuffer_words.len().checked_sub(3).unwrap();
        let draw_trigger = pushbuffer_words.split_off(draw_trigger_start);

        // Program region plus one vertex and one fragment program.
        push_incrementing(&mut pushbuffer_words, 0x1608, &[0, shader_gpu_va as u32]);
        push_immediate(&mut pushbuffer_words, 0x2000, 1);
        push_immediate(&mut pushbuffer_words, 0x2004, 0);
        push_immediate(&mut pushbuffer_words, 0x200c, 32);
        push_immediate(&mut pushbuffer_words, 0x2040, 1 | (5 << 4));
        push_immediate(&mut pushbuffer_words, 0x2044, 0x400);
        push_immediate(&mut pushbuffer_words, 0x204c, 32);

        // Vertex c1: 48 bytes at binding 1.
        push_immediate(&mut pushbuffer_words, 0x2380, 48);
        push_incrementing(&mut pushbuffer_words, 0x2384, &[0, ubo_gpu_va as u32]);
        push_immediate(&mut pushbuffer_words, 0x2410, 1 | (1 << 4));

        // Fragment c1: 80 bytes at stage-qualified binding 19.
        push_immediate(&mut pushbuffer_words, 0x2380, 80);
        push_incrementing(&mut pushbuffer_words, 0x2384, &[0, (ubo_gpu_va + 0x100) as u32]);
        push_immediate(&mut pushbuffer_words, 0x2490, 1 | (1 << 4));

        pushbuffer_words.extend_from_slice(&draw_trigger);
        let push_bytes: Vec<u8> = pushbuffer_words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();

        let mut memory = GuestMemory::new(8 * 1024 * 1024).unwrap();
        const NOP: u32 = 0xD503_201F;
        let code: Vec<u8> = [NOP].into_iter().flat_map(u32::to_le_bytes).collect();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();

        let mut v_page = vec![0u8; PAGE_SIZE];
        v_page[..fixture.vertex_bytes.len()].copy_from_slice(&fixture.vertex_bytes);
        memory.map(vertex_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&v_page)).unwrap();
        memory.set_memory_attribute(vertex_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        let mut i_page = vec![0u8; PAGE_SIZE];
        i_page[..fixture.index_bytes.len()].copy_from_slice(&fixture.index_bytes);
        memory.map(index_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&i_page)).unwrap();
        memory.set_memory_attribute(index_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        memory.map(ubo_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&ubo_page)).unwrap();
        memory.set_memory_attribute(
            ubo_cpu_va,
            PAGE_SIZE,
            MEMORY_ATTRIBUTE_UNCACHED,
            MEMORY_ATTRIBUTE_UNCACHED,
        ).unwrap();
        memory.map(shader_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&shader_page)).unwrap();
        memory.set_memory_attribute(
            shader_cpu_va,
            PAGE_SIZE,
            MEMORY_ATTRIBUTE_UNCACHED,
            MEMORY_ATTRIBUTE_UNCACHED,
        ).unwrap();

        let mut p_page = vec![0u8; PAGE_SIZE];
        p_page[..push_bytes.len()].copy_from_slice(&push_bytes);
        memory.map(push_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&p_page)).unwrap();
        memory.set_memory_attribute(push_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let token = coordinator.create_process(memory).unwrap();
        let loaded = LoadedAuthenticatedProgramNso {
            module: LoadedNsoModule {
                module_base: 0x1000,
                image_size: PAGE_SIZE as u64,
                text_address: 0x1000,
                rodata_address: None,
                data_address: None,
                bss_address: None,
                mapped_segment_count: 1,
                mapped_bytes: PAGE_SIZE as u64,
            },
            npdm: authenticated_test_metadata(),
        };
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: 8 * 1024 * 1024,
            main_stack_base: 0x3000,
            main_stack_size: PAGE_SIZE,
            module_base: 0x1000,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        let mut runtime = AuthenticatedTitleRuntime::publish_loaded_program(
            coordinator, token, loaded, &config, None,
        ).unwrap();

        let nvmap_fd = runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        let as_fd = runtime.nvdrv_open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = runtime.nvdrv_open(NvDrvDevice::NvHostGpu).unwrap();
        let ctrl_fd = runtime.nvdrv_open(NvDrvDevice::NvHostCtrl).unwrap();

        // Initialize GPU VA space (small: 0x10_0000..0x30_0000, big: 0x30_0000..0x40_0000).
        let mut as_ex = [0u8; 40];
        as_ex[0..4].copy_from_slice(&0x1_0000u32.to_le_bytes());
        as_ex[16..24].copy_from_slice(&0x10_0000u64.to_le_bytes());
        as_ex[24..32].copy_from_slice(&0x40_0000u64.to_le_bytes());
        as_ex[32..40].copy_from_slice(&0x30_0000u64.to_le_bytes());
        assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex).unwrap().result, NvResultCode::Success);

        // Helper to create, allocate, and map each guest page at its exact GPU VA.
        let mut map_page = |cpu_va: u64, gpu_va: u64| {
            let mut create = [0u8; 8];
            create[0..4].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            let reply = runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create).unwrap();
            assert_eq!(reply.result, NvResultCode::Success);
            let handle = u32::from_le_bytes(reply.output[4..8].try_into().unwrap());

            let mut alloc = [0u8; 32];
            alloc[0..4].copy_from_slice(&handle.to_le_bytes());
            alloc[8..12].copy_from_slice(&(NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED).to_le_bytes());
            alloc[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            alloc[24..32].copy_from_slice(&cpu_va.to_le_bytes());
            assert_eq!(runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc).unwrap().result, NvResultCode::Success);

            let mut map = [0u8; 56];
            map[0..4].copy_from_slice(&NVGPU_AS_FLAG_FIXED_OFFSET.to_le_bytes());
            map[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            map[8..12].copy_from_slice(&handle.to_le_bytes());
            map[24..32].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes());
            map[32..40].copy_from_slice(&gpu_va.to_le_bytes());
            assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map).unwrap().result, NvResultCode::Success);
        };
        map_page(vertex_cpu_va, fixture.vertex_gpu_va);
        map_page(index_cpu_va, fixture.index_gpu_va);
        map_page(ubo_cpu_va, ubo_gpu_va);
        map_page(shader_cpu_va, shader_gpu_va);
        map_page(push_cpu_va, push_gpu_va);

        assert_eq!(
            runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD, &nvmap_fd.to_le_bytes()).unwrap().result,
            NvResultCode::Success
        );
        assert_eq!(
            runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_BIND_CHANNEL, &gpu_fd.to_le_bytes()).unwrap().result,
            NvResultCode::Success
        );
        let mut alloc_gp = [0u8; 8];
        alloc_gp[0..4].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, &alloc_gp).unwrap().result,
            NvResultCode::Success
        );

        let entry0 = push_gpu_va as u32;
        let entry1 = ((push_gpu_va >> 32) as u32 & 0xff)
            | NVGPU_GPFIFO_ENTRY_PUSHBUFFER
            | ((pushbuffer_words.len() as u32) << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT);
        let mut inline_entry = [0u8; 8];
        inline_entry[0..4].copy_from_slice(&entry0.to_le_bytes());
        inline_entry[4..8].copy_from_slice(&entry1.to_le_bytes());

        // Unsupported HW_FORMAT flag must still fail closed.
        let mut bad_hdr = [0u8; 24];
        bad_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        bad_hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &bad_hdr, &inline_entry).unwrap().result,
            NvResultCode::NotSupported
        );

        // Waiting on an unsignaled fence must return Busy.
        let mut wait_hdr = [0u8; 24];
        wait_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        wait_hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT.to_le_bytes());
        wait_hdr[16..20].copy_from_slice(&0u32.to_le_bytes());
        wait_hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &wait_hdr, &inline_entry).unwrap().result,
            NvResultCode::Busy
        );

        // Valid GPFIFO2 submission with FENCE_GET succeeds and returns fence (0, 1).
        let mut submit_hdr = [0u8; 24];
        submit_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        submit_hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET.to_le_bytes());
        let submit_reply = runtime
            .nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &submit_hdr, &inline_entry)
            .unwrap();
        assert_eq!(submit_reply.result, NvResultCode::Success);
        let fence_id = u32::from_le_bytes(submit_reply.output[16..20].try_into().unwrap());
        let fence_val = u32::from_le_bytes(submit_reply.output[20..24].try_into().unwrap());
        assert_eq!((fence_id, fence_val), (0, 1));

        // Critical honesty invariant: max_value is 1, but min_value is STILL 0 until GPU completion!
        let mut read_req = [0u8; 8];
        read_req[0..4].copy_from_slice(&0u32.to_le_bytes());
        let max_reply = runtime.nvdrv_ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_READ_MAX, &read_req).unwrap();
        assert_eq!(u32::from_le_bytes(max_reply.output[4..8].try_into().unwrap()), 1);
        let min_reply = runtime.nvdrv_ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_READ, &read_req).unwrap();
        assert_eq!(u32::from_le_bytes(min_reply.output[4..8].try_into().unwrap()), 0);
        let mut wait_req = [0u8; 12];
        wait_req[0..4].copy_from_slice(&0u32.to_le_bytes());
        wait_req[4..8].copy_from_slice(&1u32.to_le_bytes());
        // A zero-timeout poll distinguishes a missing producer (Timeout)
        // from a threshold owned by an in-flight GPU fence (Busy).
        assert_eq!(runtime.nvdrv_ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_WAIT, &wait_req).unwrap().result, NvResultCode::Busy);
        assert_eq!(runtime.pending_gpu_submission_count().unwrap(), 1);

        // Drain & stage directly from AuthenticatedTitleRuntime's GuestMemory.
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let staged = runtime.drain_and_stage_pending_maxwell_draws(&limits).unwrap().unwrap();
        assert_eq!(staged.submission_ids.len(), 1);
        assert_eq!(staged.batch.draws.len(), 1);
        let draw = &staged.batch.draws[0];
        let v_start = draw.upload_offset as usize + draw.plan.vertex_uploads[0].staging_offset as usize;
        assert_eq!(
            &staged.batch.staging_bytes[v_start..v_start + fixture.vertex_bytes.len()],
            fixture.vertex_bytes.as_slice()
        );

        // Both independently stage-qualified c1 ranges must resolve against the
        // authenticated process mapping and contain the exact captured guest bytes.
        assert!(draw.guest_shaders.is_some());
        let shader_pair = draw.guest_shaders.as_ref().unwrap();
        assert_eq!(shader_pair.constant_buffers.get(&1), Some(&48));
        assert_eq!(shader_pair.constant_buffers.get(&19), Some(&80));
        assert_eq!(draw.plan.constant_buffer_uploads.len(), 2);

        let vertex_ubo = draw.plan.constant_buffer_uploads.iter()
            .find(|upload| upload.descriptor_binding == Some(1))
            .unwrap();
        assert_eq!(vertex_ubo.byte_len, 48);
        let vertex_ubo_start = (draw.upload_offset + vertex_ubo.staging_offset) as usize;
        assert_eq!(
            &staged.batch.staging_bytes[vertex_ubo_start..vertex_ubo_start + 48],
            &ubo_page[..48],
        );

        let fragment_ubo = draw.plan.constant_buffer_uploads.iter()
            .find(|upload| upload.descriptor_binding == Some(19))
            .unwrap();
        assert_eq!(fragment_ubo.byte_len, 80);
        let fragment_ubo_start = (draw.upload_offset + fragment_ubo.staging_offset) as usize;
        assert_eq!(
            &staged.batch.staging_bytes[fragment_ubo_start..fragment_ubo_start + 80],
            &ubo_page[0x100..0x100 + 80],
        );

        // Staging transfers the real pending submission ID but does not retire it:
        // its guest syncpoint and native resource ownership remain fence-gated.
        // Draining alone does NOT advance min_value either.
        assert_eq!(runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Only after explicit GPU fence completion does min_value advance to 1.
        let retired = runtime.complete_gpu_submissions(&staged.submission_ids).unwrap();
        assert_eq!(retired, vec![NvHostFence { id: 0, value: 1 }]);
        assert_eq!(runtime.nvdrv_syncpoint_read(0).unwrap(), 1);
        assert_eq!(runtime.nvdrv_ioctl(ctrl_fd, NVHOST_IOCTL_CTRL_SYNCPT_WAIT, &wait_req).unwrap().result, NvResultCode::Success);
        let mut waitex_req = [0u8; 16];
        waitex_req[0..4].copy_from_slice(&0u32.to_le_bytes());
        waitex_req[4..8].copy_from_slice(&1u32.to_le_bytes());
        let waitex_reply = runtime.nvdrv_ioctl(ctrl_fd, crate::nvhost_syncpoint::NVHOST_IOCTL_CTRL_SYNCPT_WAITEX, &waitex_req).unwrap();
        assert_eq!(waitex_reply.result, NvResultCode::Success);
        assert_eq!(u32::from_le_bytes(waitex_reply.output[12..16].try_into().unwrap()), 1);
        assert!(runtime.drain_and_stage_pending_maxwell_draws(&limits).unwrap().is_none());

        runtime.stop_and_release().unwrap();
    }

    #[test]
    fn unmapped_vertex_buffer_fails_drain_closed_and_fail_rewinds_idle_syncpoint() {
        use crate::guest_memory::MEMORY_ATTRIBUTE_UNCACHED;
        use crate::maxwell_vulkan_graphics_pipeline::MaxwellBringupTriangleFixture;
        use crate::nvdrv::{
            NvResultCode, NVGPU_AS_FLAG_FIXED_OFFSET, NVGPU_AS_IOCTL_ALLOC_AS_EX,
            NVGPU_AS_IOCTL_BIND_CHANNEL, NVGPU_AS_IOCTL_MAP_BUFFER_EX,
            NVGPU_AS_IOCTL_UNMAP_BUFFER, NVGPU_GPFIFO_ENTRY_PUSHBUFFER,
            NVGPU_GPFIFO_ENTRY_SIZE_SHIFT, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO,
            NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2,
            NVMAP_ALLOC_FLAG_READ_WRITE, NVMAP_ALLOC_FLAG_WAS_UNCACHED,
            NVMAP_IOC_ALLOC, NVMAP_IOC_CREATE,
        };
        use crate::nvhost_syncpoint::NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET;

        let fixture = MaxwellBringupTriangleFixture::new();
        let vertex_cpu_va = 0x10_000u64;
        let index_cpu_va = 0x11_000u64;
        let push_cpu_va = 0x12_000u64;
        let push_gpu_va = 0x22_0000u64;
        let push_bytes: Vec<u8> = fixture
            .pushbuffer_words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect();

        let mut memory = GuestMemory::new(8 * 1024 * 1024).unwrap();
        const NOP: u32 = 0xD503_201F;
        let code: Vec<u8> = [NOP].into_iter().flat_map(u32::to_le_bytes).collect();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_EXECUTE, Some(&code)).unwrap();

        let mut v_page = vec![0u8; PAGE_SIZE];
        v_page[..fixture.vertex_bytes.len()].copy_from_slice(&fixture.vertex_bytes);
        memory.map(vertex_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&v_page)).unwrap();
        memory.set_memory_attribute(vertex_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        let mut i_page = vec![0u8; PAGE_SIZE];
        i_page[..fixture.index_bytes.len()].copy_from_slice(&fixture.index_bytes);
        memory.map(index_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&i_page)).unwrap();
        memory.set_memory_attribute(index_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        let mut p_page = vec![0u8; PAGE_SIZE];
        p_page[..push_bytes.len()].copy_from_slice(&push_bytes);
        memory.map(push_cpu_va, PAGE_SIZE, Permissions::READ_WRITE, Some(&p_page)).unwrap();
        memory.set_memory_attribute(push_cpu_va, PAGE_SIZE, MEMORY_ATTRIBUTE_UNCACHED, MEMORY_ATTRIBUTE_UNCACHED).unwrap();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let token = coordinator.create_process(memory).unwrap();
        let loaded = LoadedAuthenticatedProgramNso {
            module: LoadedNsoModule {
                module_base: 0x1000,
                image_size: PAGE_SIZE as u64,
                text_address: 0x1000,
                rodata_address: None,
                data_address: None,
                bss_address: None,
                mapped_segment_count: 1,
                mapped_bytes: PAGE_SIZE as u64,
            },
            npdm: authenticated_test_metadata(),
        };
        let config = AuthenticatedTitleRuntimeConfig {
            guest_memory_budget_bytes: 8 * 1024 * 1024,
            main_stack_base: 0x3000,
            main_stack_size: PAGE_SIZE,
            module_base: 0x1000,
            ..AuthenticatedTitleRuntimeConfig::default()
        };
        let mut runtime = AuthenticatedTitleRuntime::publish_loaded_program(
            coordinator, token, loaded, &config, None,
        ).unwrap();

        let nvmap_fd = runtime.nvdrv_open(NvDrvDevice::NvMap).unwrap();
        let as_fd = runtime.nvdrv_open(NvDrvDevice::NvHostAsGpu).unwrap();
        let gpu_fd = runtime.nvdrv_open(NvDrvDevice::NvHostGpu).unwrap();

        let mut as_ex = [0u8; 40];
        as_ex[0..4].copy_from_slice(&0x1_0000u32.to_le_bytes());
        as_ex[16..24].copy_from_slice(&0x10_0000u64.to_le_bytes());
        as_ex[24..32].copy_from_slice(&0x40_0000u64.to_le_bytes());
        as_ex[32..40].copy_from_slice(&0x30_0000u64.to_le_bytes());
        assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_ALLOC_AS_EX, &as_ex).unwrap().result, NvResultCode::Success);

        let alloc_handle = |runtime: &mut AuthenticatedTitleRuntime, cpu_va: u64| -> u32 {
            let mut create = [0u8; 8];
            create[0..4].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            let reply = runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_CREATE, &create).unwrap();
            assert_eq!(reply.result, NvResultCode::Success);
            let handle = u32::from_le_bytes(reply.output[4..8].try_into().unwrap());
            let mut alloc = [0u8; 32];
            alloc[0..4].copy_from_slice(&handle.to_le_bytes());
            alloc[8..12].copy_from_slice(&(NVMAP_ALLOC_FLAG_READ_WRITE | NVMAP_ALLOC_FLAG_WAS_UNCACHED).to_le_bytes());
            alloc[12..16].copy_from_slice(&(PAGE_SIZE as u32).to_le_bytes());
            alloc[24..32].copy_from_slice(&cpu_va.to_le_bytes());
            assert_eq!(runtime.nvdrv_ioctl(nvmap_fd, NVMAP_IOC_ALLOC, &alloc).unwrap().result, NvResultCode::Success);
            handle
        };
        let map_handle = |runtime: &mut AuthenticatedTitleRuntime, handle: u32, gpu_va: u64| {
            let mut map = [0u8; 56];
            map[0..4].copy_from_slice(&NVGPU_AS_FLAG_FIXED_OFFSET.to_le_bytes());
            map[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            map[8..12].copy_from_slice(&handle.to_le_bytes());
            map[24..32].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes());
            map[32..40].copy_from_slice(&gpu_va.to_le_bytes());
            assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map).unwrap().result, NvResultCode::Success);
        };

        let v_handle = alloc_handle(&mut runtime, vertex_cpu_va);
        let i_handle = alloc_handle(&mut runtime, index_cpu_va);
        let p_handle = alloc_handle(&mut runtime, push_cpu_va);
        map_handle(&mut runtime, v_handle, fixture.vertex_gpu_va);
        map_handle(&mut runtime, i_handle, fixture.index_gpu_va);
        map_handle(&mut runtime, p_handle, push_gpu_va);

        assert_eq!(runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD, &nvmap_fd.to_le_bytes()).unwrap().result, NvResultCode::Success);
        assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_BIND_CHANNEL, &gpu_fd.to_le_bytes()).unwrap().result, NvResultCode::Success);
        let mut alloc_gp = [0u8; 8];
        alloc_gp[0..4].copy_from_slice(&16u32.to_le_bytes());
        assert_eq!(runtime.nvdrv_ioctl(gpu_fd, NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, &alloc_gp).unwrap().result, NvResultCode::Success);

        let entry0 = push_gpu_va as u32;
        let entry1 = ((push_gpu_va >> 32) as u32 & 0xff)
            | NVGPU_GPFIFO_ENTRY_PUSHBUFFER
            | ((fixture.pushbuffer_words.len() as u32) << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT);
        let mut inline_entry = [0u8; 8];
        inline_entry[0..4].copy_from_slice(&entry0.to_le_bytes());
        inline_entry[4..8].copy_from_slice(&entry1.to_le_bytes());

        let mut submit_hdr = [0u8; 24];
        submit_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        submit_hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &submit_hdr, &inline_entry).unwrap().result,
            NvResultCode::Success
        );

        // Unmap vertex buffer between GPFIFO2 CPU decode and staging drain.
        let unmap_req = fixture.vertex_gpu_va.to_le_bytes();
        assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_UNMAP_BUFFER, &unmap_req).unwrap().result, NvResultCode::Success);

        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        assert!(matches!(
            runtime.drain_and_stage_pending_maxwell_draws(&limits),
            Err(PendingDrawStageError::DrawDescription(_))
        ));
        // Neither queue was drained and no syncpoint was fabricated.
        assert_eq!(runtime.pending_gpu_submission_count().unwrap(), 1);
        assert_eq!(runtime.maxwell_command_processor_state().unwrap().draw_events().len(), 1);
        assert_eq!(runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(runtime.nvdrv_syncpoint_read_max(0).unwrap(), 1);

        // Remapping lets staging succeed; failing the submission rewinds max_value without advancing min_value.
        map_handle(&mut runtime, v_handle, fixture.vertex_gpu_va);
        let staged = runtime.drain_and_stage_pending_maxwell_draws(&limits).unwrap().unwrap();
        assert_eq!(staged.submission_ids.len(), 1);
        assert_eq!(staged.batch.draws.len(), 1);

        runtime.fail_gpu_submissions(&staged.submission_ids).unwrap();
        assert_eq!(runtime.nvdrv_syncpoint_read(0).unwrap(), 0);
        assert_eq!(runtime.nvdrv_syncpoint_read_max(0).unwrap(), 0);
        assert_eq!(runtime.pending_gpu_submission_count().unwrap(), 0);

        runtime.stop_and_release().unwrap();
    }
}

impl crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader for AuthenticatedTitleRuntime {
    type Error = AuthenticatedTitleRuntimeError;

    fn identity_and_revision(
        &self,
        guest_gpu_va: u64,
        byte_len: usize,
    ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
        self.guest_gpu_memory_identity_and_revision(guest_gpu_va, byte_len)
    }

    fn read_with_identity_and_revision(
        &self,
        guest_gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, Self::Error> {
        self.read_guest_gpu_memory_with_expected_identity(guest_gpu_va, expected, output)
    }
}

impl crate::maxwell_guest_shader_program::GuestGpuShaderProgramReader for AuthenticatedTitleRuntime {
    fn readable_contiguous_extent(
        &self,
        guest_gpu_va: u64,
    ) -> Result<u64, Self::Error> {
        self.guest_gpu_memory_readable_contiguous_extent(guest_gpu_va)
            .map(|(_, byte_len)| byte_len)
    }
}
