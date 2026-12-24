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
    reconcile_verified_cnmt_with_pfs0, CatalogValidationError, VerifiedPackageCatalog,
};
use crate::cnmt_title_loader::VerifiedCnmt;
use crate::guest_memory::{GuestMemory, MemoryError, PAGE_SIZE};
use crate::guest_memory_budget::MAXIMUM_GUEST_MEMORY_BUDGET_BYTES;
use crate::guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryObjectIdentity};
use crate::maxwell_shader_execution_context::{
    MaxwellShaderExecutionContext, MaxwellShaderExecutionContextInput,
};
use crate::maxwell_command_processor::{
    MaxwellCommandBatch, MaxwellCommandProcessorState, MaxwellDrawDescriptorSnapshot, MaxwellDrawEvent,
};
use crate::maxwell_constant_buffer_descriptor::{
    plan_guest_constant_buffer_descriptor_ranges, GuestConstantBufferDescriptorError,
    MAX_GUEST_CONSTANT_BUFFER_UPLOAD_BYTES,
};
use crate::maxwell_vulkan_draw_description::{
    build_maxwell_vulkan_draw_description, MaxwellVulkanDrawDescription,
    MaxwellVulkanDrawDescriptionError,
};
use crate::maxwell_vulkan_graphics_pipeline::{
    align_up_u64, build_vulkan_draw_command_plan, stage_draw_buffers, GraphicsDeviceLimits,
    StagedGraphicsDraw, StagedGraphicsDrawBatch, VulkanGraphicsPlanError,
    CompiledGuestGraphicsShaderPair, Gm20bShaderCompileError,
    GuestConstantBufferUpload, StagedUniformBufferBinding, plan_constant_buffer_uploads,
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
use crate::metadata_nca_loader::{
    discover_verified_cnmt_from_pfs0_package, MetadataNcaDiscoveryError,
};
use crate::nvdrv::{NvDrvDevice, NvDrvError, NvDrvReply, MAX_NVHOST_GPFIFO_INLINE_BYTES};
use crate::package::{pfs0::{Pfs0Archive, Pfs0Error}, ReadAt};
use crate::title_program_loader::LoadedAuthenticatedProgramNso;

/// Default logical guest-memory budget. Backing pages are committed lazily;
/// callers should tune this value from the device memory budget before launch.
pub const DEFAULT_GUEST_MEMORY_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;
pub const DEFAULT_PROGRAM_MODULE_BASE: u64 = 0x0800_0000;
pub const DEFAULT_MAIN_STACK_BASE: u64 = 0x6000_0000;
pub const DEFAULT_MAIN_STACK_SIZE: usize = 1024 * 1024;
pub const DEFAULT_NPDM_ENTRY_NAME: &str = "main.npdm";
pub const DEFAULT_NSO_ENTRY_NAME: &str = "main";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthenticatedTitleRuntimeError {
    InvalidConfiguration,
    Memory(MemoryError),
    Catalog(CatalogValidationError),
    MetadataNcaDiscovery(MetadataNcaDiscoveryError),
    Pfs0(Pfs0Error),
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
    GuestShaderStageConfiguration,
    UnsupportedGuestShaderResources,
    GuestConstantBufferDescriptor(GuestConstantBufferDescriptorError),
    GuestConstantBufferReadFailed,
    AllocationFailure,
}

/// One guest UBO range copied for a particular pending draw. The bytes are
/// paired with the exact process allocation identity and revision observed
/// during the copy; consumers must retain these qualifiers through submission.
#[derive(Clone, Debug)]
pub struct ResolvedGuestUniformBuffer {
    pub draw_index: usize,
    pub binding: u8,
    pub source_group: u8,
    pub gpu_address: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub bytes: Vec<u8>,
}

/// Read-only preview of verified UBO data for pending draws. Creating this
/// value never consumes draw events or nvdrv submission IDs.
#[derive(Clone, Debug)]
pub struct PendingDrawUniformBufferPreview {
    pub buffers: Vec<ResolvedGuestUniformBuffer>,
    pub total_bytes: usize,
}

/// One UBO's final location in the shared per-batch staging allocation.
/// Guest allocation identity and revision remain attached for submission checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedGuestUniformBufferBinding {
    pub draw_index: usize,
    pub binding: u8,
    pub source_group: u8,
    pub gpu_address: u64,
    pub identity: GuestGpuBufferIdentity,
    pub content_revision: u64,
    pub offset: u64,
    pub range: u64,
}

impl PendingDrawUniformBufferPreview {
    /// Append the already-resolved UBO bytes after existing vertex/index data.
    /// Requirements are keyed by draw index and shader-visible binding. The
    /// planner enforces device alignment/range limits and the shared 16 MiB cap.
    /// This method is CPU-only: it does not consume draws or submit Vulkan work.
    pub fn append_to_staging(
        &self,
        required_by_draw: &std::collections::BTreeMap<usize, std::collections::BTreeMap<u8, u64>>,
        limits: &GraphicsDeviceLimits,
        staging_bytes: &mut Vec<u8>,
    ) -> Result<Vec<StagedGuestUniformBufferBinding>, PendingDrawStageError> {
        let mut result = Vec::new();
        let mut cursor = u64::try_from(staging_bytes.len())
            .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
        if cursor > MAX_GRAPHICS_DRAW_UPLOAD_BYTES
            || self.buffers.iter().any(|buffer| !required_by_draw.contains_key(&buffer.draw_index))
        {
            return Err(PendingDrawStageError::GuestConstantBufferReadFailed);
        }
        let base_offset = cursor;
        let mut appended = Vec::new();

        for (&draw_index, required) in required_by_draw {
            let mut uploads = Vec::new();
            for buffer in self.buffers.iter().filter(|buffer| buffer.draw_index == draw_index) {
                uploads.try_reserve(1)
                    .map_err(|_| PendingDrawStageError::AllocationFailure)?;
                uploads.push(GuestConstantBufferUpload {
                    binding: buffer.binding,
                    bytes: &buffer.bytes,
                });
            }
            let (placements, end) = plan_constant_buffer_uploads(
                required,
                &uploads,
                cursor,
                limits,
            ).map_err(PendingDrawStageError::Plan)?;
            let end_usize = usize::try_from(end)
                .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
            if end_usize > MAX_GRAPHICS_DRAW_UPLOAD_BYTES as usize {
                return Err(PendingDrawStageError::Plan(VulkanGraphicsPlanError::UploadBudgetExceeded));
            }
            let appended_len = end_usize.checked_sub(base_offset as usize)
                .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
            if appended_len > MAX_GRAPHICS_DRAW_UPLOAD_BYTES as usize {
                return Err(PendingDrawStageError::Plan(VulkanGraphicsPlanError::UploadBudgetExceeded));
            }
            appended.try_reserve(appended_len.saturating_sub(appended.len()))
                .map_err(|_| PendingDrawStageError::AllocationFailure)?;
            appended.resize(appended_len, 0);

            for placement in placements {
                let source = self.buffers.iter().find(|buffer| {
                    buffer.draw_index == draw_index && buffer.binding == placement.binding
                }).ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let start = usize::try_from(placement.offset)
                    .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let len = usize::try_from(placement.range)
                    .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let end = start.checked_add(len)
                    .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let relative_start = start.checked_sub(base_offset as usize)
                    .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let relative_end = relative_start.checked_add(len)
                    .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let target = appended.get_mut(relative_start..relative_end)
                    .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                if source.bytes.len() != len {
                    return Err(PendingDrawStageError::GuestConstantBufferReadFailed);
                }
                target.copy_from_slice(&source.bytes);
                result.try_reserve(1)
                    .map_err(|_| PendingDrawStageError::AllocationFailure)?;
                result.push(StagedGuestUniformBufferBinding {
                    draw_index,
                    binding: placement.binding,
                    source_group: source.source_group,
                    gpu_address: source.gpu_address,
                    identity: source.identity,
                    content_revision: source.content_revision,
                    offset: placement.offset,
                    range: placement.range,
                });
            }
            cursor = end;
        }

        if result.len() != self.buffers.len() {
            return Err(PendingDrawStageError::GuestConstantBufferReadFailed);
        }
        staging_bytes.try_reserve(appended.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        staging_bytes.extend_from_slice(&appended);
        Ok(result)
    }
}

/// Validated, staged Maxwell draw batch paired with the `nvdrv` submission IDs
/// that must NOT advance their syncpoints until Vulkan finishes executing it.
#[derive(Clone, Debug)]
pub struct PendingGpuDrawBatch {
    pub batch: StagedGraphicsDrawBatch,
    pub submission_ids: Vec<u64>,
}

/// Resource-aware draw batch carrying generation/revision-qualified guest UBO
/// payload placements alongside the ordinary vertex/index staging batch.
/// Existing PendingGpuDrawBatch layout and legacy API remain unchanged.
#[derive(Clone, Debug)]
pub struct PendingGpuDrawBatchWithUniforms {
    pub pending: PendingGpuDrawBatch,
    pub uniform_buffers: Vec<StagedGuestUniformBufferBinding>,
}

impl From<MemoryError> for AuthenticatedTitleRuntimeError {
    fn from(value: MemoryError) -> Self { Self::Memory(value) }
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct GuestGraphicsShaderCacheKey {
    vertex_slot: u8,
    vertex_memory_handle: u32,
    vertex_generation: u64,
    vertex_offset: u64,
    vertex_revision: u64,
    fragment_slot: u8,
    fragment_memory_handle: u32,
    fragment_generation: u64,
    fragment_offset: u64,
    fragment_revision: u64,
}

const MAX_GUEST_GRAPHICS_SHADER_CACHE_ENTRIES: usize = 64;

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
    guest_graphics_shader_cache: std::collections::BTreeMap<
        GuestGraphicsShaderCacheKey,
        std::sync::Arc<CompiledGuestGraphicsShaderPair>,
    >,
    released: bool,
}

impl AuthenticatedTitleRuntime {
    /// Discover and authenticate the metadata NCA directly from an NSP/PFS0
    /// source, then feed the resulting typed VerifiedCnmt into the same
    /// process-owned title-loading path used by explicit verified callers.
    ///
    /// The package is streamed through ReadAt; it is not copied into memory.
    /// Meta NCA Sign1, section integrity, CNMT trailing digest, full package
    /// catalog reconciliation, Program NCA hash, NPDM ACID, NCA Sign2, and NSO
    /// loading remain mandatory. The XCI metadata discovery API is separate
    /// until the runtime's PFS0 catalog loader is generalized to HFS0.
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

        let memory = GuestMemory::new(config.guest_memory_budget_bytes)?;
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

        Self::publish_loaded_program(coordinator, token, loaded_program, &config)
    }

    #[cfg(test)]
    pub(crate) fn publish_loaded_program_for_tests(
        coordinator: GuestProcessSessionCoordinator,
        token: GuestProcessToken,
        loaded_program: LoadedAuthenticatedProgramNso,
        config: &AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        Self::publish_loaded_program(coordinator, token, loaded_program, config)
    }

    fn publish_loaded_program(
        mut coordinator: GuestProcessSessionCoordinator,
        token: GuestProcessToken,
        loaded_program: LoadedAuthenticatedProgramNso,
        config: &AuthenticatedTitleRuntimeConfig,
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
            guest_graphics_shader_cache: std::collections::BTreeMap::new(),
            released: false,
        })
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

    /// Copy a process-owned GPU range while capturing its allocation identity
    /// and content revision atomically with the bytes.
    pub fn read_guest_gpu_memory_with_identity_and_revision(
        &self,
        guest_gpu_va: u64,
        output: &mut [u8],
    ) -> Result<(GuestGpuBufferIdentity, u64), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.read_guest_gpu_memory_with_identity_and_revision(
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

    fn guest_graphics_shader_pair_for_draw(
        &self,
        event: &MaxwellDrawEvent,
    ) -> Result<
        Option<(GuestGraphicsShaderCacheKey, std::sync::Arc<CompiledGuestGraphicsShaderPair>)>,
        PendingDrawStageError,
    > {
        let mut vertex_slot = None;
        let mut fragment_slot = None;
        let mut any_graphics_stage = false;
        for (slot, binding) in event.shader_state.stages.iter().enumerate() {
            if !binding.enabled() {
                continue;
            }
            any_graphics_stage = true;
            match binding.stage_id() {
                0 | 1 if vertex_slot.is_none() => vertex_slot = Some(slot as u8),
                5 if fragment_slot.is_none() => fragment_slot = Some(slot as u8),
                _ => return Err(PendingDrawStageError::GuestShaderStageConfiguration),
            }
        }
        if !any_graphics_stage {
            return Ok(None);
        }
        let (Some(vertex_slot), Some(fragment_slot)) = (vertex_slot, fragment_slot) else {
            return Err(PendingDrawStageError::GuestShaderStageConfiguration);
        };

        let vertex = read_guest_maxwell_shader_program_to_exit(
            &event.shader_state, vertex_slot, self,
        ).map_err(PendingDrawStageError::GuestShaderImage)?;
        let fragment = read_guest_maxwell_shader_program_to_exit(
            &event.shader_state, fragment_slot, self,
        ).map_err(PendingDrawStageError::GuestShaderImage)?;
        let key = GuestGraphicsShaderCacheKey {
            vertex_slot,
            vertex_memory_handle: vertex.identity.memory_handle,
            vertex_generation: vertex.identity.allocation_generation,
            vertex_offset: vertex.identity.allocation_offset,
            vertex_revision: vertex.content_revision,
            fragment_slot,
            fragment_memory_handle: fragment.identity.memory_handle,
            fragment_generation: fragment.identity.allocation_generation,
            fragment_offset: fragment.identity.allocation_offset,
            fragment_revision: fragment.content_revision,
        };
        if let Some(cached) = self.guest_graphics_shader_cache.get(&key) {
            return Ok(Some((key, std::sync::Arc::clone(cached))));
        }
        let compiled = CompiledGuestGraphicsShaderPair::from_gm20b_programs(
            &vertex.image,
            &fragment.image,
        ).map_err(PendingDrawStageError::GuestShaderTranslation)?;
        Ok(Some((key, std::sync::Arc::new(compiled))))
    }

    /// Resolve and copy all shader-required guest UBO ranges for pending draws.
    /// This is a non-consuming preflight: draw events and nvdrv submissions stay
    /// queued if any descriptor, mapping, allocation, or read is invalid.
    pub fn preview_pending_maxwell_draw_uniform_buffers(
        &self,
    ) -> Result<PendingDrawUniformBufferPreview, PendingDrawStageError> {
        if self.released {
            return Err(PendingDrawStageError::Runtime(
                AuthenticatedTitleRuntimeError::Released,
            ));
        }
        let paired = self.coordinator.maxwell_draw_events_with_descriptors(&self.token)
            .map_err(|error| PendingDrawStageError::Runtime(error.into()))?;
        let mut buffers = Vec::new();
        let mut total_bytes = 0usize;

        for (draw_index, (event, descriptor_snapshot)) in paired.iter().enumerate() {
            let Some((_, shader_pair)) = self.guest_graphics_shader_pair_for_draw(event)? else {
                continue;
            };
            if shader_pair.constant_buffers.is_empty() {
                continue;
            }
            let ranges = plan_guest_constant_buffer_descriptor_ranges(
                &descriptor_snapshot.groups,
                &shader_pair.constant_buffers,
            ).map_err(PendingDrawStageError::GuestConstantBufferDescriptor)?;

            for range in ranges {
                let byte_len = usize::try_from(range.byte_len)
                    .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
                let next_total = total_bytes.checked_add(byte_len)
                    .ok_or(PendingDrawStageError::GuestConstantBufferReadFailed)?;
                if byte_len == 0 || next_total > MAX_GUEST_CONSTANT_BUFFER_UPLOAD_BYTES {
                    return Err(PendingDrawStageError::GuestConstantBufferReadFailed);
                }
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(byte_len)
                    .map_err(|_| PendingDrawStageError::AllocationFailure)?;
                bytes.resize(byte_len, 0);
                let (identity, content_revision) = self
                    .read_guest_gpu_memory_with_identity_and_revision(range.gpu_address, &mut bytes)
                    .map_err(|_| PendingDrawStageError::GuestConstantBufferReadFailed)?;
                buffers.try_reserve(1)
                    .map_err(|_| PendingDrawStageError::AllocationFailure)?;
                buffers.push(ResolvedGuestUniformBuffer {
                    draw_index,
                    binding: range.binding,
                    source_group: range.source_group,
                    gpu_address: range.gpu_address,
                    identity,
                    content_revision,
                    bytes,
                });
                total_bytes = next_total;
            }
        }

        Ok(PendingDrawUniformBufferPreview { buffers, total_bytes })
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
        let mut total_bytes = 0u64;
        let mut offsets = Vec::new();
        offsets
            .try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        for event in events {
            let description = build_maxwell_vulkan_draw_description(event, self)
                .map_err(PendingDrawStageError::DrawDescription)?;
            let plan = build_vulkan_draw_command_plan(&description, limits)
                .map_err(PendingDrawStageError::Plan)?;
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
        let mut shader_cache_updates = Vec::new();
        shader_cache_updates
            .try_reserve_exact(plans.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        for ((plan, upload_offset), event) in plans
            .into_iter()
            .zip(offsets.into_iter())
            .zip(events.iter())
        {
            let start = upload_offset as usize;
            let len = plan.total_staging_bytes as usize;
            let end = start + len;
            stage_draw_buffers(&plan, self, &mut staging_bytes[start..end])
                .map_err(PendingDrawStageError::Plan)?;
            let guest_shaders = self.guest_graphics_shader_pair_for_draw(event)?;
            // The legacy staging result has no UBO payload channel yet. Keep
            // its fail-closed behavior until the resource-aware executor path
            // consumes the previewed bytes and emits real descriptor bindings.
            if guest_shaders.as_ref().is_some_and(|(_, pair)| !pair.constant_buffers.is_empty()) {
                return Err(PendingDrawStageError::UnsupportedGuestShaderResources);
            }
            if let Some((key, pair)) = guest_shaders.as_ref() {
                shader_cache_updates.push((*key, std::sync::Arc::clone(pair)));
            }
            staged_draws.push(StagedGraphicsDraw {
                plan,
                upload_offset,
                guest_shaders: guest_shaders.map(|(_, pair)| pair),
            });
        }

        // Cache publication happens only after every draw image and staging
        // range in this batch has been validated. Entries are capped per title.
        for (key, pair) in shader_cache_updates {
            if self.guest_graphics_shader_cache.len() >= MAX_GUEST_GRAPHICS_SHADER_CACHE_ENTRIES
                && !self.guest_graphics_shader_cache.contains_key(&key)
            {
                if let Some(oldest) = self.guest_graphics_shader_cache.keys().next().copied() {
                    self.guest_graphics_shader_cache.remove(&oldest);
                }
            }
            self.guest_graphics_shader_cache.insert(key, pair);
        }

        // All descriptions, plans, and generation/revision-checked copies
        // succeeded — now drain both queues atomically.
        let _ = self
            .coordinator
            .take_maxwell_draw_events(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;
        let submission_ids = self
            .coordinator
            .take_pending_gpu_submission_ids(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;

        Ok(Some(PendingGpuDrawBatch {
            batch: StagedGraphicsDrawBatch {
                draws: staged_draws,
                staging_bytes,
            },
            submission_ids,
        }))
    }


    /// Stage pending guest draws together with the exact UBO ranges resolved
    /// for each draw. Unlike the legacy method, this returns a separate
    /// resource-aware wrapper so the existing public batch layout is preserved.
    ///
    /// This still does not submit Vulkan descriptors; consumers must use the
    /// returned binding metadata in the descriptor-aware executor path.
    pub fn drain_and_stage_pending_maxwell_draws_with_uniforms(
        &mut self,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatchWithUniforms>, PendingDrawStageError> {
        if self.released {
            return Err(PendingDrawStageError::Runtime(
                AuthenticatedTitleRuntimeError::Released,
            ));
        }
        let events = self.maxwell_command_processor_state()
            .map_err(PendingDrawStageError::Runtime)?
            .draw_events();
        let pending_count = self.coordinator.pending_gpu_submission_count(&self.token)
            .map_err(|error| PendingDrawStageError::Runtime(error.into()))?;
        if events.is_empty() && pending_count == 0 {
            return Ok(None);
        }

        // Read-only preview pairs each event with its exact B197 descriptor
        // snapshot and performs process-owned, generation/revision-checked reads.
        let uniform_preview = self.preview_pending_maxwell_draw_uniform_buffers()?;
        let mut plans = Vec::new();
        plans.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut offsets = Vec::new();
        offsets.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut total_bytes = 0u64;

        for event in events.iter().copied() {
            let description = build_maxwell_vulkan_draw_description(event, self)
                .map_err(PendingDrawStageError::DrawDescription)?;
            let plan = build_vulkan_draw_command_plan(&description, limits)
                .map_err(PendingDrawStageError::Plan)?;
            let aligned_offset = align_up_u64(total_bytes, DRAW_STAGING_ALIGNMENT_BYTES)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let next_total = aligned_offset.checked_add(plan.total_staging_bytes)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            if next_total > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(PendingDrawStageError::Plan(VulkanGraphicsPlanError::UploadBudgetExceeded));
            }
            offsets.push(aligned_offset);
            plans.push(plan);
            total_bytes = next_total;
        }

        let total_usize = usize::try_from(total_bytes)
            .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
        let mut staging_bytes = Vec::new();
        staging_bytes.try_reserve_exact(total_usize)
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        staging_bytes.resize(total_usize, 0);

        let mut staged_draws = Vec::new();
        staged_draws.try_reserve_exact(plans.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut shader_cache_updates = Vec::new();
        shader_cache_updates.try_reserve_exact(plans.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        let mut required_by_draw = std::collections::BTreeMap::new();

        for (draw_index, ((plan, upload_offset), event)) in plans.into_iter()
            .zip(offsets.into_iter())
            .zip(events.iter().copied())
            .enumerate()
        {
            let start = usize::try_from(upload_offset)
                .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let len = usize::try_from(plan.total_staging_bytes)
                .map_err(|_| PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let end = start.checked_add(len)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let target = staging_bytes.get_mut(start..end)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::StagingBufferTooSmall))?;
            stage_draw_buffers(&plan, self, target)
                .map_err(PendingDrawStageError::Plan)?;

            let guest_shaders = self.guest_graphics_shader_pair_for_draw(&event)?;
            if let Some((key, pair)) = guest_shaders.as_ref() {
                if !pair.constant_buffers.is_empty() {
                    required_by_draw.insert(draw_index, pair.constant_buffers.clone());
                }
                shader_cache_updates.push((*key, std::sync::Arc::clone(pair)));
            }
            staged_draws.push(StagedGraphicsDraw {
                plan,
                upload_offset,
                guest_shaders: guest_shaders.map(|(_, pair)| pair),
            });
        }

        // Append UBO payloads only after every vertex/index range is staged.
        // append_to_staging validates all placements first and commits bytes
        // only after every draw/binding has passed.
        let uniform_bindings = uniform_preview.append_to_staging(
            &required_by_draw,
            limits,
            &mut staging_bytes,
        )?;

        // Cache publication and queue consumption happen only after the full
        // draw + UBO batch has been validated and copied successfully.
        for (key, pair) in shader_cache_updates {
            if self.guest_graphics_shader_cache.len() >= MAX_GUEST_GRAPHICS_SHADER_CACHE_ENTRIES
                && !self.guest_graphics_shader_cache.contains_key(&key)
            {
                if let Some(oldest) = self.guest_graphics_shader_cache.keys().next().copied() {
                    self.guest_graphics_shader_cache.remove(&oldest);
                }
            }
            self.guest_graphics_shader_cache.insert(key, pair);
        }
        let _ = self.coordinator.take_maxwell_draw_events(&self.token)
            .map_err(|error| PendingDrawStageError::Runtime(error.into()))?;
        let submission_ids = self.coordinator.take_pending_gpu_submission_ids(&self.token)
            .map_err(|error| PendingDrawStageError::Runtime(error.into()))?;

        Ok(Some(PendingGpuDrawBatchWithUniforms {
            pending: PendingGpuDrawBatch {
                batch: StagedGraphicsDrawBatch { draws: staged_draws, staging_bytes },
                submission_ids,
            },
            uniform_buffers: uniform_bindings,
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
        ).unwrap()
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

        let fixture = MaxwellBringupTriangleFixture::new();
        let push_cpu_va = 0x12_000u64;
        let vertex_cpu_va = 0x10_000u64;
        let index_cpu_va = 0x11_000u64;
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
            coordinator, token, loaded, &config,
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

            let mut map = [0u8; 40];
            map[0..4].copy_from_slice(&NVGPU_AS_FLAG_FIXED_OFFSET.to_le_bytes());
            map[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            map[8..12].copy_from_slice(&handle.to_le_bytes());
            map[24..32].copy_from_slice(&(PAGE_SIZE as u64).to_le_bytes());
            map[32..40].copy_from_slice(&gpu_va.to_le_bytes());
            assert_eq!(runtime.nvdrv_ioctl(as_fd, NVGPU_AS_IOCTL_MAP_BUFFER_EX, &map).unwrap().result, NvResultCode::Success);
        };
        map_page(vertex_cpu_va, fixture.vertex_gpu_va);
        map_page(index_cpu_va, fixture.index_gpu_va);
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
            | ((fixture.pushbuffer_words.len() as u32) << NVGPU_GPFIFO_ENTRY_SIZE_SHIFT);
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
            coordinator, token, loaded, &config,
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
            let mut map = [0u8; 40];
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
    #[test]
    fn guest_uniform_preview_appends_aligned_payload_transactionally() {
        let preview = PendingDrawUniformBufferPreview {
            buffers: vec![ResolvedGuestUniformBuffer {
                draw_index: 2,
                binding: 5,
                source_group: 1,
                gpu_address: 0x4000,
                identity: GuestGpuBufferIdentity {
                    memory_handle: 7,
                    allocation_generation: 3,
                    allocation_offset: 0x20,
                },
                content_revision: 9,
                bytes: vec![0x5a; 16],
            }],
            total_bytes: 16,
        };
        let mut required = std::collections::BTreeMap::new();
        required.insert(2, std::collections::BTreeMap::from([(5, 16)]));
        let limits = GraphicsDeviceLimits::vulkan_1_1_minimum();
        let mut staging = vec![0xa5; 17];

        let bindings = preview.append_to_staging(&required, &limits, &mut staging).unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].draw_index, 2);
        assert_eq!(bindings[0].binding, 5);
        assert_eq!(bindings[0].source_group, 1);
        assert_eq!(bindings[0].offset, 256);
        assert_eq!(bindings[0].range, 16);
        assert_eq!(bindings[0].identity.allocation_generation, 3);
        assert_eq!(&staging[..17], &[0xa5; 17]);
        assert!(staging[17..256].iter().all(|byte| *byte == 0));
        assert_eq!(&staging[256..272], &[0x5a; 16]);

        let mut invalid_required = std::collections::BTreeMap::new();
        invalid_required.insert(2, std::collections::BTreeMap::from([(6, 16)]));
        let original = staging.clone();
        assert!(preview.append_to_staging(&invalid_required, &limits, &mut staging).is_err());
        assert_eq!(staging, original);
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
