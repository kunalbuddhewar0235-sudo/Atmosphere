#![allow(clippy::items_after_test_module)] // Keep focused subsystem regression modules beside the state and ABI they verify.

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
#[cfg(test)]
use crate::guest_memory_budget::MAXIMUM_GUEST_MEMORY_BUDGET_BYTES;
use crate::guest_memory_budget::{
    DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES,
    MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES, SWITCH_STANDARD_APPLICATION_POOL_BYTES,
};
use crate::guest_gpu_memory_map::{GuestGpuBufferIdentity, GuestGpuMemoryObjectIdentity};
use crate::maxwell_shader_execution_context::{
    MaxwellShaderExecutionContext, MaxwellShaderExecutionContextInput,
};

use crate::maxwell_live_draw_resources::{
    stage_guest_draw_resources_with_cache,
    GuestRenderTargetSnapshotCache, LiveDrawResourceError, StagedGuestDrawResources,
};
use crate::maxwell_texture_upload::TextureDeviceCapabilities;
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
    DRAW_STAGING_ALIGNMENT_BYTES, MAX_GRAPHICS_DRAW_UPLOAD_BYTES,
};
use crate::maxwell_guest_shader_program::{
    read_guest_maxwell_shader_program, GuestMaxwellShaderImageError,
    GuestMaxwellShaderProgramImage,
};
use crate::nvhost_syncpoint::NvHostFence;
use crate::parallel_runtime_contracts::ResourceAccess;
use crate::guest_process::GuestProcessState;
use crate::cheat_vm::{
    AtmosphereCheatVm, CheatMemoryRegion, CheatProcessMemoryLayout,
    validate_cheat_program, CheatVmError, GuestProcessCheatMemory, MAX_PROGRAM_WORDS,
};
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
    discover_verified_cnmt_from_pfs0_package, discover_verified_cnmt_from_xci_inspection,
    MetadataNcaDiscoveryError,
};
use crate::package::xci::{XciError, XciReader};
use crate::nca_romfs::open_program_nca_romfs_from_owned_package;
use crate::nvdrv::{NvDrvDevice, NvDrvError, NvDrvReply, MAX_NVHOST_GPFIFO_INLINE_BYTES};
use crate::package::{pfs0::{Pfs0Archive, Pfs0Error}, ReadAt};
use crate::title_program_loader::LoadedAuthenticatedProgramNso;

/// Default logical title budget is 1 GiB. The runtime may be explicitly
/// configured up to the 3,285 MiB Switch ApplicationPool ceiling; Android
/// resident backing remains independently constrained by fresh memory samples.
pub const DEFAULT_GUEST_MEMORY_BUDGET_BYTES: u64 =
    DEFAULT_TITLE_GUEST_MEMORY_BUDGET_BYTES;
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
    XciPackage(Pfs0Error),
    Xci(XciError),
    Process(GuestProcessCoordinatorError),
    ThreadPolicy(AuthenticatedGuestThreadPolicyError),
    NvDrv(NvDrvError),
    RomFs(String),
    LayeredFs(crate::layered_fs::LayeredFsError),
    CheatVm(CheatVmError),
    ServiceRegistrationFailed,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingDrawStageError {
    Runtime(AuthenticatedTitleRuntimeError),
    DrawDescription(MaxwellVulkanDrawDescriptionError<AuthenticatedTitleRuntimeError>),
    Plan(VulkanGraphicsPlanError),
    LiveDrawResources(LiveDrawResourceError<AuthenticatedTitleRuntimeError>),
    AllocationFailure,
}

/// Validated, staged Maxwell draw batch paired with the `nvdrv` submission IDs
/// that must NOT advance their syncpoints until Vulkan finishes executing it.
#[derive(Clone, Debug)]
pub struct PendingGpuDrawBatch {
    pub batch: StagedGraphicsDrawBatch,
    pub draw_resources: Vec<Option<StagedGuestDrawResources>>,
    pub submission_ids: Vec<u64>,
}

impl From<CheatVmError> for AuthenticatedTitleRuntimeError {
    fn from(value: CheatVmError) -> Self { Self::CheatVm(value) }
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

/// Explicit title parameters. guest_memory_budget_bytes is the initial
/// resident host-backing allowance; the logical guest mapping budget remains
/// the Switch 1 standard application pool and is charged separately.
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
            || self.guest_memory_budget_bytes > MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES
            || self.npdm_entry_name.is_empty()
            || self.nso_entry_name.is_empty()
            || !self.module_base.is_multiple_of(PAGE_SIZE as u64)
            || !self.main_stack_base.is_multiple_of(PAGE_SIZE as u64)
            || self.main_stack_size < PAGE_SIZE
            || !self.main_stack_size.is_multiple_of(PAGE_SIZE)
            || stack_top & 0xF != 0
        {
            return Err(AuthenticatedTitleRuntimeError::InvalidConfiguration);
        }
        Ok(())
    }
}

/// One authenticated title instance. The coordinator owns the process,
/// address space, scheduler, synchronization runtime and thread resources.
pub struct AuthenticatedTitleRuntime {
    coordinator: GuestProcessSessionCoordinator,
    token: GuestProcessToken,
    loaded_program: LoadedAuthenticatedProgramNso,
    thread_policy: AuthenticatedGuestThreadCreatePolicy,
    dispatcher: GuestSvcDispatcher,
    cheat_vm: AtmosphereCheatVm,
    cheat_memory_layout: CheatProcessMemoryLayout,
    cheat_program_words: Vec<u32>,
    cheat_program_enabled: bool,
    released: bool,
}

impl AuthenticatedTitleRuntime {
    /// Discover and authenticate the metadata NCA directly from an NSP/PFS0
    /// source, then feed the resulting typed VerifiedCnmt into the process-
    /// owned title-loading path. The XCI entry point projects secure HFS0
    /// entries through the same bounded ReadAt package interface.
    ///
    /// Package bytes are not copied into memory. Metadata CNMT digest checks,
    /// Program NCA Sign1/section integrity, NPDM ACID, NCA Sign2 and NSO
    /// loading remain mandatory.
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

    /// Owned-source variant of `load_from_pfs0_source` that also mounts the
    /// Program NCA's IVFC-verified RomFS section (if present) directly into
    /// `fsp-srv` for zero-copy positional streaming (`<= 1 MiB` chunks).
    pub fn load_from_owned_pfs0_source(
        source: std::sync::Arc<dyn ReadAt + Send + Sync>,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        config.validate()?;
        let cnmt = discover_verified_cnmt_from_pfs0_package(
            source.as_ref(),
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )
        .map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
        let package =
            Pfs0Archive::parse(source.as_ref()).map_err(AuthenticatedTitleRuntimeError::Pfs0)?;
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)?;
        let program_id_offset = config.program_id_offset;
        let mut runtime = Self::load_from_verified_package(
            &package,
            &cnmt,
            prod_keys_contents,
            title_keys_contents,
            config,
        )?;
        // Fail closed if a RomFS section exists and fails IVFC/header validation.
        if let Some(romfs) = crate::nca_romfs::open_program_nca_romfs_from_owned_pfs0(
            source,
            &cnmt,
            &catalog,
            prod_keys_contents,
            title_keys_contents,
            program_id_offset,
        )
        .map_err(|error| AuthenticatedTitleRuntimeError::RomFs(format!("{error:?}")))?
        {
            runtime.attach_romfs(romfs)?;
        }
        Ok(runtime)
    }

    /// Load an XCI title through the same authenticated Program NCA loader
    /// used for NSP. The secure HFS0 index is projected into a zero-copy
    /// package catalog so Program NCA, .tik, ExeFS and RomFS all address the
    /// original XCI file. Only bounded headers/metadata are parsed; launch does
    /// not SHA-256 the entire multi-GB Program NCA.
    pub fn load_from_owned_xci_source(
        source: std::sync::Arc<dyn ReadAt + Send + Sync>,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        config: AuthenticatedTitleRuntimeConfig,
    ) -> Result<Self, AuthenticatedTitleRuntimeError> {
        config.validate()?;
        let inspection = XciReader::parse(source.as_ref())
            .map_err(AuthenticatedTitleRuntimeError::Xci)?;
        let cnmt = discover_verified_cnmt_from_xci_inspection(
            &inspection,
            prod_keys_contents,
            title_keys_contents,
            config.filesystem_index,
        )
        .map_err(AuthenticatedTitleRuntimeError::MetadataNcaDiscovery)?;
        let package = inspection.secure_package_archive()
            .map_err(AuthenticatedTitleRuntimeError::XciPackage)?;
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt)?;

        let program_id_offset = config.program_id_offset;
        let mut runtime = Self::load_from_verified_package(
            &package,
            &cnmt,
            prod_keys_contents,
            title_keys_contents,
            config,
        )?;
        if let Some(romfs) = open_program_nca_romfs_from_owned_package(
            source.clone(),
            &package,
            &cnmt,
            &catalog,
            prod_keys_contents,
            title_keys_contents,
            program_id_offset,
        )
        .map_err(|error| AuthenticatedTitleRuntimeError::RomFs(format!("{error:?}")))?
        {
            runtime.attach_romfs(romfs)?;
        }
        Ok(runtime)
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

        let memory = GuestMemory::new_with_backing_budget(
            SWITCH_STANDARD_APPLICATION_POOL_BYTES,
            config.guest_memory_budget_bytes,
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

        let cheat_memory_layout = CheatProcessMemoryLayout {
            main_nso: CheatMemoryRegion {
                base: loaded_program.module.module_base,
                size: loaded_program.module.image_size,
            },
            ..CheatProcessMemoryLayout::default()
        };
        Ok(Self {
            coordinator,
            token,
            loaded_program,
            thread_policy,
            dispatcher,
            cheat_vm: AtmosphereCheatVm::new(),
            cheat_memory_layout,
            cheat_program_words: Vec::new(),
            cheat_program_enabled: false,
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
        // SVC 0x01 allocates the process-owned heap at runtime. Refresh the
        // DMNT Heap base from that authoritative process record before each
        // cheat tick; never infer a heap VA from title metadata or host guesses.
        let process_heap = self.coordinator.with_process_mut(
            &self.token,
            |session, _, _| session.heap_region(),
        )?;
        self.cheat_memory_layout.heap = process_heap.map_or(
            CheatMemoryRegion::default(),
            |(base, size)| CheatMemoryRegion { base, size },
        );

        // Atmosphère's VM runs on the title process once per guest scheduler
        // turn. The current controller snapshot supplies the key-condition mask.
        if self.cheat_program_enabled && !self.cheat_program_words.is_empty() {
            let coordinator = &mut self.coordinator;
            let token = &self.token;
            let vm = &mut self.cheat_vm;
            let layout = self.cheat_memory_layout;
            let words = &self.cheat_program_words;
            coordinator.with_process_mut(token, |session, _, _| {
                let memory = session.address_space_mut().ok_or(CheatVmError::MemoryFault)?;
                let mut adapter = GuestProcessCheatMemory::new(memory, layout);
                vm.execute(words, &mut adapter, input_snapshot.buttons, 10_000)
            }).map_err(|_| CheatVmError::MemoryFault)??;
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

    /// Replace the title-scoped cheat list. Programs are validated before
    /// publication, and failed validation leaves the previous list intact.
    pub fn set_cheat_program(
        &mut self,
        program_words: &[u32],
        enabled: bool,
    ) -> Result<(), CheatVmError> {
        if self.released || program_words.len() > MAX_PROGRAM_WORDS {
            return Err(CheatVmError::ProgramTooLarge);
        }
        // Decode and validate the complete instruction/control-flow stream
        // against a rejecting adapter without performing guest memory writes.
        validate_cheat_program(program_words)?;
        self.cheat_program_words.clear();
        self.cheat_program_words.extend_from_slice(program_words);
        self.cheat_program_enabled = enabled && !program_words.is_empty();
        self.cheat_vm.reset();
        Ok(())
    }

    pub fn clear_cheat_program(&mut self) {
        self.cheat_program_enabled = false;
        self.cheat_program_words.clear();
        self.cheat_vm.reset();
    }

    /// Execute a bounded Atmosphère DMNT program against this authenticated
    /// title's process-owned GuestMemory. Each invocation is serialized with
    /// guest execution and every write inherits GuestMemory permission checks.
    pub fn execute_cheat_program(
        &mut self,
        program_words: &[u32],
        held_key_mask: u64,
        instruction_budget: usize,
    ) -> Result<u64, CheatVmError> {
        if self.released {
            return Err(CheatVmError::MemoryFault);
        }
        let coordinator = &mut self.coordinator;
        let token = &self.token;
        let vm = &mut self.cheat_vm;
        let layout = self.cheat_memory_layout;
        coordinator.with_process_mut(token, |session, _, _| {
            // Read session metadata before borrowing its address space mutably.
            let heap_region = session.heap_region();
            let memory = session.address_space_mut().ok_or(CheatVmError::MemoryFault)?;
            // SVC 0x01 owns the live heap extent. Refresh it from the process
            // session instead of accepting a host-supplied address guess.
            let mut process_layout = layout;
            if let Some((base, size)) = heap_region {
                process_layout.heap = CheatMemoryRegion { base, size };
            } else {
                process_layout.heap = CheatMemoryRegion::default();
            }
            let mut adapter = GuestProcessCheatMemory::new(memory, process_layout);
            vm.execute(program_words, &mut adapter, held_key_mask, instruction_budget)
        }).map_err(|_| CheatVmError::MemoryFault)?
    }

    /// Pause or resume the title-scoped DMNT VM without stopping guest execution.
    /// This is the host control surface corresponding to FF0/FF1 process opcodes.
    pub fn set_cheat_process_paused(&mut self, paused: bool) -> Result<(), CheatVmError> {
        if self.released {
            return Err(CheatVmError::MemoryFault);
        }
        self.cheat_vm.set_paused(paused);
        Ok(())
    }

    /// Reset VM registers and loop state when changing or unloading a title.
    pub fn reset_cheat_vm(&mut self) {
        self.cheat_vm.reset();
    }

    /// Register a mapped process heap/alias/ASLR extent. This never maps memory
    /// or changes its permissions; it only exposes an already-readable guest
    /// range to relative cheat instructions.
    pub fn register_cheat_memory_region(
        &mut self,
        memory_type: u8,
        base: u64,
        size: u64,
    ) -> Result<(), CheatVmError> {
        if self.released || !(1..=3).contains(&memory_type)
            || base == 0 || size == 0
            || !base.is_multiple_of(PAGE_SIZE as u64)
            || !size.is_multiple_of(PAGE_SIZE as u64)
            || base.checked_add(size).is_none()
        {
            return Err(CheatVmError::MemoryFault);
        }
        let coordinator = &mut self.coordinator;
        let token = &self.token;
        coordinator.with_process_mut(token, |session, _, _| {
            let memory = session.address_space().ok_or(CheatVmError::MemoryFault)?;
            let last = base.checked_add(size - 1).ok_or(CheatVmError::MemoryFault)?;
            if !memory.validate_read(base, 1) || !memory.validate_read(last, 1) {
                return Err(CheatVmError::MemoryFault);
            }
            Ok(())
        }).map_err(|_| CheatVmError::MemoryFault)??;
        let region = CheatMemoryRegion { base, size };
        match memory_type {
            1 => self.cheat_memory_layout.heap = region,
            2 => self.cheat_memory_layout.alias = region,
            3 => self.cheat_memory_layout.aslr = region,
            _ => return Err(CheatVmError::InvalidMemoryType(u32::from(memory_type))),
        }
        Ok(())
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

    /// Recompress a bounded set of already-idle LZ4 pages with Zstandard.
    /// This must run off the render/CPU thread after the fast pressure pass.
    pub fn recompress_idle_guest_memory_zstd(
        &mut self,
        maximum_pages: usize,
    ) -> Result<crate::guest_memory::GuestMemoryZstdRecompressionReport, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.recompress_idle_guest_memory_zstd(
            &self.token, maximum_pages,
        )?)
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

    /// Return compressed and recycled guest backing still consuming host RAM.
    pub fn guest_memory_auxiliary_backing_bytes(
        &self,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_memory_auxiliary_backing_bytes(&self.token)?)
    }

    /// Return resident guest CPU backing committed by this authenticated title.
    pub fn guest_memory_committed_bytes(
        &self,
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.guest_memory_committed_bytes(&self.token)?)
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

    /// Write exact bytes back to the authenticated title's writable GPU
    /// allocation. This is used by Vulkan render-target readback only after
    /// the associated submission fence has signaled.
    pub fn write_guest_gpu_memory_with_expected_identity(
        &mut self,
        guest_gpu_va: u64,
        expected: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
        expected_revision: u64,
        input: &[u8],
    ) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.write_guest_gpu_memory_with_expected_identity(
            &self.token, guest_gpu_va, expected, expected_revision, input,
        )?)
    }

    /// Prevalidate and commit the complete guest render-target readback
    /// batch while holding the authenticated process memory lock.
    pub fn write_guest_gpu_memory_batch_with_expected_identity(
        &mut self,
        writes: &[crate::guest_gpu_memory_map::GuestGpuMemoryWriteRequest<'_>],
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.write_guest_gpu_memory_batch_with_expected_identity(
            &self.token, writes,
        )?;
        Ok(())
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

    /// Atomically validate, plan, and stage every pending Maxwell draw event
    /// directly from this title's process-owned `GuestMemory`, capturing the
    /// queued `nvdrv` submission IDs so the Vulkan backend advances syncpoints
    /// ONLY after real GPU fence completion.
    ///
    /// On any validation, limit, memory-identity, revision, or budget error,
    /// pending draw events and submission IDs remain untouched and no syncpoint
    /// is advanced.
    /// Atomically stage guest draw geometry and its exact B197 shader/UBO/
    /// texture/depth resources. The queues are consumed only after every
    /// guest read, mapping-identity/revision check, shader translation and
    /// upload-plan validation succeeds.
    pub fn drain_and_stage_pending_maxwell_draws_with_caps(
        &mut self,
        limits: &GraphicsDeviceLimits,
        texture_caps: &TextureDeviceCapabilities,
    ) -> Result<Option<PendingGpuDrawBatch>, PendingDrawStageError> {
        if self.released {
            return Err(PendingDrawStageError::Runtime(
                AuthenticatedTitleRuntimeError::Released,
            ));
        }
        let events = self.maxwell_command_processor_state()
            .map_err(PendingDrawStageError::Runtime)?
            .draw_events();
        let pending_count = self.coordinator.pending_gpu_submission_count(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;
        if events.is_empty() && pending_count == 0 {
            return Ok(None);
        }

        let mut plans = Vec::new();
        let mut draw_states = Vec::new();
        let mut draw_resources = Vec::new();
        let mut offsets = Vec::new();
        plans.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        draw_states.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        draw_resources.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;
        offsets.try_reserve_exact(events.len())
            .map_err(|_| PendingDrawStageError::AllocationFailure)?;

        let mut total_bytes = 0u64;
        let mut render_target_snapshot_cache = GuestRenderTargetSnapshotCache::default();
        for event in events {
            let description = build_maxwell_vulkan_draw_description(event, self)
                .map_err(PendingDrawStageError::DrawDescription)?;
            let plan = build_vulkan_draw_command_plan(&description, limits)
                .map_err(PendingDrawStageError::Plan)?;
            let resources = stage_guest_draw_resources_with_cache(
                event, self, texture_caps, &mut render_target_snapshot_cache,
            ).map_err(PendingDrawStageError::LiveDrawResources)?;
            let aligned_offset = align_up_u64(total_bytes, DRAW_STAGING_ALIGNMENT_BYTES)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            let next_total = aligned_offset.checked_add(plan.total_staging_bytes)
                .ok_or(PendingDrawStageError::Plan(VulkanGraphicsPlanError::ArithmeticOverflow))?;
            if next_total > MAX_GRAPHICS_DRAW_UPLOAD_BYTES {
                return Err(PendingDrawStageError::Plan(VulkanGraphicsPlanError::UploadBudgetExceeded));
            }
            offsets.push(aligned_offset);
            draw_states.push((
                description.render_state,
                description.render_target_state,
                description.shader_state,
                description.texture_state,
            ));
            plans.push(plan);
            draw_resources.push(resources);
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
        for ((plan, upload_offset), (render_state, render_target_state, shader_state, texture_state)) in
            plans.into_iter().zip(offsets.into_iter()).zip(draw_states.into_iter())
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
                render_state,
                render_target_state,
                shader_state,
                texture_state,
            });
        }

        // Transaction commit: only after geometry, shaders and every resource
        // are staged do the event and submission queues get consumed.
        let _ = self.coordinator.take_maxwell_draw_events(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;
        let submission_ids = self.coordinator.take_pending_gpu_submission_ids(&self.token)
            .map_err(|e| PendingDrawStageError::Runtime(e.into()))?;

        Ok(Some(PendingGpuDrawBatch {
            batch: StagedGraphicsDrawBatch { draws: staged_draws, staging_bytes },
            draw_resources,
            submission_ids,
        }))
    }

    pub fn drain_and_stage_pending_maxwell_draws(
        &mut self,
        limits: &GraphicsDeviceLimits,
    ) -> Result<Option<PendingGpuDrawBatch>, PendingDrawStageError> {
        self.drain_and_stage_pending_maxwell_draws_with_caps(
            limits,
            &TextureDeviceCapabilities::vulkan_1_1_adreno_baseline(),
        )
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

    /// Attach the resolved mod > update > base filesystem to the running
    /// authenticated title. The coordinator also registers its DLC indices
    /// with the process-owned aoc:u IPC service.
    pub fn attach_mounted_title_filesystem(
        &mut self,
        filesystem: crate::mounted_title_fs::MountedTitleFileSystem,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.attach_mounted_title_filesystem(&self.token, filesystem)?;
        Ok(())
    }

    /// Build and attach the full authenticated BKTR update mount for this
    /// process. The base/update CNMT and catalogs must be the verified
    /// snapshots used to open the packages; sources are immutable SAF-backed
    /// positional readers. The mount publishes the resulting title FS and its
    /// DLC indices to FSP/AOC in one coordinator operation.
    #[allow(clippy::too_many_arguments)]
    pub fn mount_verified_bktr_update(
        &mut self,
        base_reader: std::sync::Arc<crate::romfs::RomFsReader>,
        base_package_source: std::sync::Arc<dyn crate::package::ReadAt + Send + Sync>,
        base_archive: &crate::package::pfs0::Pfs0Archive<'_>,
        base_cnmt: &VerifiedCnmt,
        base_catalog: &VerifiedPackageCatalog,
        update_package_source: std::sync::Arc<dyn crate::package::ReadAt + Send + Sync>,
        update_archive: &crate::package::pfs0::Pfs0Archive<'_>,
        update_cnmt: &VerifiedCnmt,
        update_catalog: &VerifiedPackageCatalog,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        program_id_offset: u8,
        mods: Vec<std::sync::Arc<crate::romfs::RomFsReader>>,
        dlc: Vec<(u32, std::sync::Arc<crate::romfs::RomFsReader>)>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let mounted = crate::mounted_title_fs::MountedTitleFileSystem::new_with_verified_nca_bktr_update(
            base_cnmt.summary().title_id,
            base_reader,
            base_package_source,
            base_archive,
            base_cnmt,
            base_catalog,
            update_package_source,
            update_archive,
            update_cnmt,
            update_catalog,
            prod_keys_contents,
            title_keys_contents,
            program_id_offset,
            mods,
            dlc,
        ).map_err(AuthenticatedTitleRuntimeError::LayeredFs)?;
        self.coordinator.attach_mounted_title_filesystem(&self.token, mounted)?;
        Ok(())
    }

    /// Authenticated identity of the running Program, used to bind
    /// subsequently imported DLC packages to the live title.
    pub fn base_application_id(&self) -> Result<u64, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.authenticated_program_id(&self.token)
            .map_err(AuthenticatedTitleRuntimeError::Process)
    }

    /// Attach one already-authenticated DLC reader to the live title's
    /// isolated AOC namespace and publish its CNMT-derived AOC index.
    pub fn attach_verified_dlc_reader(
        &mut self,
        dlc_index: u32,
        reader: std::sync::Arc<crate::romfs::RomFsReader>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        let base_title_id = self.coordinator.authenticated_program_id(&self.token)?;
        self.coordinator.attach_verified_dlc_reader(&self.token, base_title_id, dlc_index, reader)?;
        Ok(())
    }

    /// Attach a locally staged LayeredFS mod directory to the authenticated title.
    /// The directory layer confines every lookup to its canonicalized root.
    pub fn attach_layeredfs_mod_from_directory(
        &mut self,
        root: impl AsRef<std::path::Path>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released { return Err(AuthenticatedTitleRuntimeError::Released); }
        let base_title_id = self.base_application_id()?;
        let layer = crate::layered_fs::DirectoryReadOnlyLayer::open(root)
            .map_err(AuthenticatedTitleRuntimeError::LayeredFs)?;
        self.coordinator.attach_layeredfs_mod(
            &self.token, base_title_id, std::sync::Arc::new(layer),
        )?;
        Ok(())
    }

    pub fn attach_romfs(
        &mut self,
        source: std::sync::Arc<dyn crate::romfs::RomFsSource>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.attach_romfs(&self.token, source)?;
        Ok(())
    }

    /// Register the DLC indices from an authenticated mounted-title
    /// composition with this process's aoc:u service.
    pub fn register_mounted_title_dlc(
        &mut self,
        mounted: &crate::mounted_title_fs::MountedTitleFileSystem,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.set_installed_dlc_indices(
            &self.token,
            mounted.dlc_indices().collect(),
        )?;
        Ok(())
    }

    /// Diagnostic snapshot of the indices currently exposed through aoc:u.
    pub fn installed_dlc_indices(
        &self,
    ) -> Result<Vec<u32>, AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        Ok(self.coordinator.installed_dlc_indices(&self.token)?)
    }

    pub fn signal_vi_vsync(&mut self) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.signal_vi_vsync(&self.token)?;
        Ok(())
    }

    pub fn attach_audio_sink(
        &mut self,
        sink: Box<dyn crate::horizon_audren::AudrenAudioSink>,
    ) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.attach_audio_sink(&self.token, sink)?;
        Ok(())
    }

    pub fn detach_audio_sink(&mut self) -> Result<(), AuthenticatedTitleRuntimeError> {
        if self.released {
            return Err(AuthenticatedTitleRuntimeError::Released);
        }
        self.coordinator.detach_audio_sink(&self.token)?;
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
        DEFAULT_GUEST_MEMORY_BUDGET_BYTES == 1024 * 1024 * 1024
            && DEFAULT_GUEST_MEMORY_BUDGET_BYTES >= DEFAULT_MAIN_STACK_SIZE as u64
            && DEFAULT_GUEST_MEMORY_BUDGET_BYTES <= MAXIMUM_TITLE_GUEST_MEMORY_BUDGET_BYTES
            && DEFAULT_PROGRAM_MODULE_BASE.is_multiple_of(PAGE_SIZE as u64)
            && DEFAULT_MAIN_STACK_BASE.is_multiple_of(PAGE_SIZE as u64)
            && DEFAULT_MAIN_STACK_SIZE.is_multiple_of(PAGE_SIZE)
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
            NVGPU_IOCTL_CHANNEL_ALLOC_GPFIFO, NVGPU_IOCTL_CHANNEL_SET_NVMAP_FD,
            NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, NVMAP_ALLOC_FLAG_READ_WRITE,
            NVMAP_ALLOC_FLAG_WAS_UNCACHED, NVMAP_IOC_ALLOC, NVMAP_IOC_CREATE,
        };
        use crate::nvhost_syncpoint::{
            NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET, NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT,
            NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT, NVGPU_SUBMIT_GPFIFO_FLAGS_SYNC_FENCE,
            NVHOST_IOCTL_CTRL_SYNCPT_READ,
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

        // Hardware GPFIFO entries encode GET as a dword address and use
        // LENGTH[30:10]. Only USER/MAIN/PROCEED semantics are accepted here.
        let entry0 = (push_gpu_va as u32) & 0xFFFF_FFFC;
        let entry1 = ((push_gpu_va >> 32) as u32 & 0xff)
            | ((fixture.pushbuffer_words.len() as u32) << 10);
        let mut inline_entry = [0u8; 8];
        inline_entry[0..4].copy_from_slice(&entry0.to_le_bytes());
        inline_entry[4..8].copy_from_slice(&entry1.to_le_bytes());

        // SYNC_FENCE uses sync-fd handles which this backend does not expose.
        let mut bad_hdr = [0u8; 24];
        bad_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        bad_hdr[12..16].copy_from_slice(&NVGPU_SUBMIT_GPFIFO_FLAGS_SYNC_FENCE.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &bad_hdr, &inline_entry).unwrap().result,
            NvResultCode::NotSupported
        );

        // Waiting on an unsignaled fence must return Busy.
        let mut wait_hdr = [0u8; 24];
        wait_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        wait_hdr[12..16].copy_from_slice(
            &(NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_WAIT | NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT).to_le_bytes()
        );
        wait_hdr[16..20].copy_from_slice(&0u32.to_le_bytes());
        wait_hdr[20..24].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            runtime.nvdrv_ioctl2(gpu_fd, NVGPU_IOCTL_CHANNEL_SUBMIT_GPFIFO2, &wait_hdr, &inline_entry).unwrap().result,
            NvResultCode::Busy
        );

        // Valid GPFIFO2 submission with FENCE_GET succeeds and returns fence (0, 1).
        let mut submit_hdr = [0u8; 24];
        submit_hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        submit_hdr[12..16].copy_from_slice(
            &(NVGPU_SUBMIT_GPFIFO_FLAGS_FENCE_GET | NVGPU_SUBMIT_GPFIFO_FLAGS_HW_FORMAT).to_le_bytes()
        );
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
}

impl crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader for AuthenticatedTitleRuntime {
    type Error = AuthenticatedTitleRuntimeError;

    fn session_identity(&self) -> (u64, u64) {
        (self.token.manager_identity(), self.token.process_id())
    }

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

impl crate::maxwell_vulkan_draw_description::GuestGpuMemoryWriter for AuthenticatedTitleRuntime {
    fn write_with_expected_identity_and_revision(
        &mut self,
        guest_gpu_va: u64,
        expected: GuestGpuBufferIdentity,
        expected_revision: u64,
        input: &[u8],
    ) -> Result<u64, Self::Error> {
        self.write_guest_gpu_memory_with_expected_identity(guest_gpu_va, expected, expected_revision, input)
    }

    fn write_batch_with_expected_identity_and_revision(
        &mut self,
        writes: &[crate::guest_gpu_memory_map::GuestGpuMemoryWriteRequest<'_>],
    ) -> Result<(), Self::Error> {
        self.write_guest_gpu_memory_batch_with_expected_identity(writes)
    }
}
