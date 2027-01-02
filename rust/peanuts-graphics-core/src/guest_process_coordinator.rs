//! Single-owner coordinator for multiple Rust guest process sessions.
//!
//! The coordinator owns each process session, scheduler and sync runtime.
//! Process wait handles are registered through this owner so it can fan out
//! start/terminal state changes to every importing process. A generation-scoped
//! subscription prevents stale process IDs from receiving notifications for a
//! recreated address space and prevents a repeated start callback from
//! re-signaling a handle after ResetSignal.

use std::alloc::{alloc, dealloc, Layout};
use std::collections::HashMap;
use std::ptr::NonNull;

use crate::a64_cpu::A64State;
use crate::guest_handles::GuestHandle;
use crate::guest_memory::{GuestMemory, MemoryError};
use crate::guest_memory_pools::PoolReservation;
use crate::guest_gpu_memory_map::{
    GuestGpuMemoryMap, GuestGpuMemoryMapError, GuestGpuMemoryObjectIdentity,
};
use crate::maxwell_shader_execution_context::{
    MaxwellShaderExecutionContext, MaxwellShaderExecutionContextError,
    MaxwellShaderExecutionContextInput, MaxwellShaderResourceBinding,
    MAXIMUM_MAXWELL_SHADER_CONTEXTS_PER_PROCESS,
};
use crate::maxwell_command_processor::{
    MaxwellCommandBatch, MaxwellCommandProcessorError, MaxwellCommandProcessorState,
    MaxwellDrawEvent,
};
use crate::guest_process::{
    GuestProcessError, GuestProcessSession, GuestProcessState,
};
use crate::guest_process_manager::{
    GuestProcessManager, GuestProcessManagerState, GuestProcessToken,
};
use crate::guest_scheduler::{
    EnqueueResult, GuestRoundRobinScheduler, GuestSchedulerStep,
};
use crate::guest_sync_abi::GuestSyncSvcResult;
use crate::guest_sync_runtime::GuestSyncRuntime;
use crate::horizon_ipc::{GuestIpcRuntime, HorizonIpcError};
use crate::nvdrv::{NvDrvDevice, NvDrvError, NvDrvReply};
use crate::process_nvdrv_memory::ProcessNvDrvMemoryApi;
use crate::hid_input::HidInputSnapshot;
use crate::guest_thread_create::{
    AuthenticatedGuestMainThreadPolicy, AuthenticatedGuestThreadCreatePolicy,
    AuthenticatedGuestThreadPolicyError, GuestThreadEntropySource,
};
use crate::guest_thread_resources::GuestThreadResourceError;
use crate::guest_thread_transaction::{
    GuestCreatedThread, GuestThreadResourceManager, GuestThreadTransactionError,
};
use crate::horizon_svc::{GuestSvcDispatcher, GuestThreadSvcRuntime};
use crate::npdm::AuthenticatedNpdmMetadata;
use crate::cnmt_catalog::VerifiedPackageCatalog;
use crate::cnmt_title_loader::VerifiedCnmt;
use crate::package::pfs0::Pfs0Archive;
use crate::title_program_loader::{
    load_program_nso_with_authenticated_npdm_from_verified_title,
    load_program_nso_with_authenticated_npdm_from_authenticated_title_with_memory_pools,
    load_program_nso_with_authenticated_npdm_from_authenticated_title_with_memory_pools_and_ticket_packages,
    load_program_nso_with_authenticated_npdm_from_authenticated_title_with_ticket_packages,
    AuthenticatedProgramNsoLoadError, LoadedAuthenticatedProgramNso,
};

/// First session-local thread ID assigned to the process bootstrap thread.
pub const GUEST_MAIN_THREAD_ID: u64 = 1;

/// Errors returned by the multi-process session coordinator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestProcessCoordinatorError {
    InvalidToken,
    OutOfResource,
    Process(GuestProcessError),
    Memory(MemoryError),
    GpuMemoryMap(GuestGpuMemoryMapError),
    MaxwellShaderContext(MaxwellShaderExecutionContextError),
    MaxwellCommandProcessor(MaxwellCommandProcessorError),
    Synchronization(GuestSyncSvcResult),
    Ipc(HorizonIpcError),
    NvDrv(NvDrvError),
    ThreadResourceInitialization(GuestThreadResourceError),
    ThreadResources(GuestThreadTransactionError),
    AuthenticatedMainThreadPolicy(AuthenticatedGuestThreadPolicyError),
    MissingAuthenticatedMainThreadPolicy,
    AuthenticatedProgramMismatch,
    LoadedProgramImageRangeInvalid,
    LoadedProgramEntryInvalid,
    LoadedProgramStackInvalid,
    AuthenticatedProgramLoad(AuthenticatedProgramNsoLoadError),
    SchedulerAdmission(EnqueueResult),
    SelfProcessWaitUnsupported,
    ProcessNotTerminal,
    ProcessAlreadyTerminal,
    NotificationsPending,
    InvariantFailure,
}

impl From<GuestProcessError> for GuestProcessCoordinatorError {
    fn from(error: GuestProcessError) -> Self {
        Self::Process(error)
    }
}

impl From<MemoryError> for GuestProcessCoordinatorError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl From<GuestGpuMemoryMapError> for GuestProcessCoordinatorError {
    fn from(error: GuestGpuMemoryMapError) -> Self {
        Self::GpuMemoryMap(error)
    }
}

impl From<MaxwellShaderExecutionContextError> for GuestProcessCoordinatorError {
    fn from(error: MaxwellShaderExecutionContextError) -> Self {
        Self::MaxwellShaderContext(error)
    }
}

impl From<MaxwellCommandProcessorError> for GuestProcessCoordinatorError {
    fn from(error: MaxwellCommandProcessorError) -> Self {
        Self::MaxwellCommandProcessor(error)
    }
}

impl From<GuestSyncSvcResult> for GuestProcessCoordinatorError {
    fn from(error: GuestSyncSvcResult) -> Self {
        Self::Synchronization(error)
    }
}

impl From<NvDrvError> for GuestProcessCoordinatorError {
    fn from(error: NvDrvError) -> Self {
        Self::NvDrv(error)
    }
}

impl From<GuestThreadTransactionError> for GuestProcessCoordinatorError {
    fn from(error: GuestThreadTransactionError) -> Self {
        Self::ThreadResources(error)
    }
}

struct RawAllocationGuard {
    pointer: NonNull<u8>,
    layout: Layout,
}

impl Drop for RawAllocationGuard {
    fn drop(&mut self) {
        // SAFETY: the pointer was allocated with this exact layout and has not
        // been transferred to Box when this guard is dropped.
        unsafe { dealloc(self.pointer.as_ptr(), self.layout); }
    }
}

fn try_box_with_allocator<T>(
    build: impl FnOnce() -> T,
    allocate: impl FnOnce(Layout) -> *mut u8,
) -> Result<Box<T>, ()> {
    let layout = Layout::new::<T>();
    if layout.size() == 0 {
        return Ok(Box::new(build()));
    }
    let pointer = NonNull::new(allocate(layout).cast::<T>()).ok_or(())?;
    let guard = RawAllocationGuard {
        pointer: pointer.cast(),
        layout,
    };
    // SAFETY: the allocation is aligned for T, has sufficient size, and is
    // uniquely owned by the guard until the initialized value becomes a Box.
    unsafe { pointer.as_ptr().write(build()); }
    let boxed = unsafe { Box::from_raw(pointer.as_ptr()) };
    core::mem::forget(guard);
    Ok(boxed)
}

fn try_box<T>(build: impl FnOnce() -> T) -> Result<Box<T>, ()> {
    try_box_with_allocator(build, |layout| {
        // SAFETY: Layout was constructed for the target type; null is handled.
        unsafe { alloc(layout) }
    })
}

struct ManagedGuestProcess {
    process_id: u64,
    /// Charges the fixed Rust process/IPC/scheduler object to the shared
    /// Horizon System-core budget for its complete lifetime.
    _system_core_reservation: Option<PoolReservation>,
    session: GuestProcessSession,
    scheduler: GuestRoundRobinScheduler,
    sync_runtime: GuestSyncRuntime,
    ipc_runtime: GuestIpcRuntime,
    thread_resources: GuestThreadResourceManager,
    gpu_memory_map: GuestGpuMemoryMap,
    maxwell_shader_contexts: HashMap<u64, MaxwellShaderExecutionContext>,
    maxwell_command_processor: MaxwellCommandProcessorState,
    next_maxwell_shader_context_id: u64,
    main_thread_policy: Option<AuthenticatedGuestMainThreadPolicy>,
}

#[derive(Clone, Copy)]
struct ProcessWaitSubscription {
    waiter_process_id: u64,
    target_process_id: u64,
    target_generation: u64,
    start_notified: bool,
    terminal_notified: bool,
}

/// Read-only diagnostic snapshot for one process's owned thread resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestThreadResourceSnapshot {
    pub processor_slots_in_use: usize,
    pub thread_local_regions: usize,
    pub pending_tlr_releases: usize,
}

/// Single-owner multi-process lifecycle coordinator.
///
/// It is intentionally not a parallel host scheduler. Callers execute a
/// process turn through the crate-controlled with_process_mut path; after the
/// turn returns, lifecycle transitions are reconciled and imported process
/// wait handles are notified. A waiter that is not at the Ready synchronization
/// boundary is retried on its next coordinated turn. Process IDs and address
/// space generations are separate identities and are never conflated.
pub struct GuestProcessSessionCoordinator {
    manager: GuestProcessManager,
    // Each process owns a large IPC/NvDrv runtime. Keep that state on the
    // heap rather than constructing a several-hundred-kilobyte stack local.
    processes: Vec<Option<Box<ManagedGuestProcess>>>,
    process_indices: HashMap<u64, usize>,
    free_slots: Vec<usize>,
    subscriptions: Vec<ProcessWaitSubscription>,
}

impl Default for GuestProcessSessionCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestProcessSessionCoordinator {
    pub fn new() -> Self {
        Self {
            manager: GuestProcessManager::new(),
            processes: Vec::new(),
            process_indices: HashMap::new(),
            free_slots: Vec::new(),
            subscriptions: Vec::new(),
        }
    }

    /// Create a process identity, guest address space and per-process Rust
    /// scheduler/synchronization runtime as one transaction.
    pub fn create_process(
        &mut self,
        address_space: GuestMemory,
    ) -> Result<GuestProcessToken, GuestProcessCoordinatorError> {
        self.process_indices
            .try_reserve(1)
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        if self.free_slots.is_empty() {
            self.processes
                .try_reserve(1)
                .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        }
        // Reserve room for every process slot to become free. Releasing a
        // process is allocation-free and cannot fail halfway through teardown.
        let required_free_capacity = self.processes.len()
            .saturating_add(usize::from(self.free_slots.is_empty()));
        let additional_free_capacity =
            required_free_capacity.saturating_sub(self.free_slots.len());
        self.free_slots
            .try_reserve(additional_free_capacity)
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;

        let mut thread_resources = GuestThreadResourceManager::new()
            .map_err(GuestProcessCoordinatorError::ThreadResourceInitialization)?;

        let mut token = GuestProcessToken::default();
        if !self.manager.create_process(&mut token) {
            return Err(GuestProcessCoordinatorError::OutOfResource);
        }
        let process_id = token.process_id();

        let mut session = GuestProcessSession::new();
        if let Err(error) = session
            .create(address_space)
            .and_then(|()| session.bind_address_space_owner(process_id))
        {
            let _ = self.manager.terminate_process(&token);
            let _ = self.manager.release_process(&mut token);
            return Err(GuestProcessCoordinatorError::Process(error));
        }

        if let Err(error) = thread_resources.bind_process(&session) {
            let _ = self.manager.terminate_process(&token);
            let _ = self.manager.release_process(&mut token);
            return Err(GuestProcessCoordinatorError::ThreadResources(error));
        }
        let system_core_reservation = match session.memory_pools() {
            Some(pools) => match pools.reserve_system_core(
                core::mem::size_of::<ManagedGuestProcess>() as u64,
            ) {
                Ok(reservation) => Some(reservation),
                Err(_) => {
                    let _ = self.manager.terminate_process(&token);
                    let _ = self.manager.release_process(&mut token);
                    return Err(GuestProcessCoordinatorError::OutOfResource);
                }
            },
            None => None,
        };
        let ipc_runtime = match session.memory_pools() {
            Some(pools) => GuestIpcRuntime::new_with_memory_pools(pools),
            None => GuestIpcRuntime::new(),
        };

        let record = match try_box(|| ManagedGuestProcess {
            process_id,
            _system_core_reservation: system_core_reservation,
            session,
            scheduler: GuestRoundRobinScheduler::new(),
            sync_runtime: GuestSyncRuntime::new(),
            ipc_runtime,
            thread_resources,
            gpu_memory_map: GuestGpuMemoryMap::new(),
            maxwell_shader_contexts: HashMap::new(),
            maxwell_command_processor: MaxwellCommandProcessorState::default(),
            next_maxwell_shader_context_id: 1,
            main_thread_policy: None,
        }) {
            Ok(record) => record,
            Err(()) => {
                let _ = self.manager.terminate_process(&token);
                let _ = self.manager.release_process(&mut token);
                return Err(GuestProcessCoordinatorError::OutOfResource);
            }
        };
        let slot = self.free_slots.pop().unwrap_or(self.processes.len());

        if slot == self.processes.len() {
            self.processes.push(Some(record));
        } else {
            let Some(entry) = self.processes.get_mut(slot) else {
                let _ = self.manager.terminate_process(&token);
                let _ = self.manager.release_process(&mut token);
                return Err(GuestProcessCoordinatorError::InvariantFailure);
            };
            if entry.is_some() {
                let _ = self.manager.terminate_process(&token);
                let _ = self.manager.release_process(&mut token);
                self.free_slots.push(slot);
                return Err(GuestProcessCoordinatorError::InvariantFailure);
            }
            *entry = Some(record);
        }

        if self.process_indices.contains_key(&process_id) {
            self.processes[slot] = None;
            self.free_slots.push(slot);
            let _ = self.manager.terminate_process(&token);
            let _ = self.manager.release_process(&mut token);
            return Err(GuestProcessCoordinatorError::InvariantFailure);
        }
        self.process_indices.insert(process_id, slot);
        Ok(token)
    }

    /// Bind the verified NPDM capability selected by the Rust ExeFS loader.
    /// This must happen before the process enters Loading/Ready or creates
    /// guest threads. The opaque metadata is never reconstructed from caller
    /// supplied affinity integers.
    pub fn bind_authenticated_program_metadata(
        &mut self,
        token: &GuestProcessToken,
        metadata: &AuthenticatedNpdmMetadata,
        expected_program_id: u64,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot]
            .as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let main_thread_policy = AuthenticatedGuestMainThreadPolicy::from_authenticated_npdm(
            metadata,
            expected_program_id,
        )
        .map_err(GuestProcessCoordinatorError::AuthenticatedMainThreadPolicy)?;
        record
            .session
            .bind_authenticated_program_metadata(metadata)
            .map_err(GuestProcessCoordinatorError::Process)?;
        record.main_thread_policy = Some(main_thread_policy);
        Ok(())
    }

    /// Run the production CNMT/catalog -> Program NCA -> authenticated
    /// NPDM -> NSO pipeline directly against this coordinator-owned process
    /// address space. This prevents callers from loading into a temporary
    /// GuestMemory and accidentally passing a descriptor for another address
    /// space to initialize_loaded_program_main_thread.
    ///
    /// The loader validates CNMT and the reconciled package catalog, hashes the
    /// Program NCA, authenticates NCA Sign1/Sign2 and the filesystem integrity
    /// tree, authenticates NPDM against the decrypted NCA program ID, then
    /// maps MOD0-validated/relocated NSO segments transactionally into this
    /// exact process memory.
    ///
    /// The process must still be Created and threadless. On loader failure the
    /// NSO mapper rolls back all mappings created by that load; on success the
    /// returned authenticated descriptor can be passed to
    /// initialize_loaded_program_main_thread once the caller has mapped its
    /// bounded writable stack region in the same GuestMemory.
    #[allow(clippy::too_many_arguments)]
    pub fn load_authenticated_program_nso_for_process(
        &mut self,
        token: &GuestProcessToken,
        package: &Pfs0Archive<'_>,
        cnmt: &VerifiedCnmt,
        catalog: &VerifiedPackageCatalog,
        prod_keys_contents: &[u8],
        title_keys_contents: Option<&[u8]>,
        program_id_offset: u8,
        filesystem_index: usize,
        npdm_entry_name: &str,
        nso_entry_name: &str,
        module_base: u64,
    ) -> Result<LoadedAuthenticatedProgramNso, GuestProcessCoordinatorError> {
        self.load_authenticated_program_nso_for_process_with_ticket_packages(
            token,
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
            module_base,
        )
    }

    /// Variant used when the Program NCA is selected from an update package
    /// but its matching embedded ticket/certificate pair may reside in the
    /// base package. Program metadata/catalog reconciliation still uses only
    /// the selected owning package.
    #[allow(clippy::too_many_arguments)]
    pub fn load_authenticated_program_nso_for_process_with_ticket_packages(
        &mut self,
        token: &GuestProcessToken,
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
        module_base: u64,
    ) -> Result<LoadedAuthenticatedProgramNso, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        if self.manager.process_state(process_id)
            == Some(GuestProcessManagerState::Exited)
        {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot]
            .as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;

        if record.session.state() != GuestProcessState::Created
            || record.session.thread_count() != 0
            || record.session.authenticated_program_id().is_some()
        {
            return Err(GuestProcessCoordinatorError::Process(
                GuestProcessError::InvalidState,
            ));
        }
        let memory_pools = record.session.memory_pools();
        let memory = record.session.address_space_mut().ok_or(
            GuestProcessCoordinatorError::Process(GuestProcessError::InvalidState),
        )?;

        let result = match memory_pools.as_ref() {
            Some(pools) => load_program_nso_with_authenticated_npdm_from_authenticated_title_with_memory_pools_and_ticket_packages(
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
                pools,
            ),
            None => load_program_nso_with_authenticated_npdm_from_authenticated_title_with_ticket_packages(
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
            ),
        };
        result.map_err(GuestProcessCoordinatorError::AuthenticatedProgramLoad)
    }

    /// Bind an already verified Program NCA/NPDM/NSO loader result to this
    /// process, finish the process load state, and create its initial thread.
    ///
    /// The caller must have passed the same GuestMemory to create_process that
    /// it supplied to the production title loader. That memory must contain the
    /// complete ordered NSO module set and a separately mapped writable stack.
    /// The entry PC is the first loaded module (rtld when present); stack_base and
    /// stack_size identify the caller-selected, page-bounded stack allocation.
    /// No guessed stack size or unauthenticated affinity fields are introduced here.
    ///
    /// This operation may be retried when main-thread resource reservation
    /// fails: the NPDM binding and Ready process state are retained, but no
    /// thread is published until the complete main-thread transaction succeeds.
    /// Map a fresh private stack inside the process-owned GuestMemory, then
    /// initialize the authenticated main thread against that same address
    /// space. Mapping is rolled back if NPDM policy or thread publication fails.
    pub fn initialize_loaded_program_main_thread_with_owned_stack(
        &mut self,
        token: &GuestProcessToken,
        loaded: &LoadedAuthenticatedProgramNso,
        expected_program_id: u64,
        stack_base: u64,
        stack_size: usize,
    ) -> Result<GuestCreatedThread, GuestProcessCoordinatorError> {
        let stack_size_u64 = u64::try_from(stack_size)
            .map_err(|_| GuestProcessCoordinatorError::LoadedProgramStackInvalid)?;
        let stack_top = stack_base.checked_add(stack_size_u64)
            .ok_or(GuestProcessCoordinatorError::LoadedProgramStackInvalid)?;
        if stack_size < crate::guest_memory::PAGE_SIZE
            || stack_base % crate::guest_memory::PAGE_SIZE as u64 != 0
            || stack_size % crate::guest_memory::PAGE_SIZE != 0
            || stack_top & 0xF != 0
        {
            return Err(GuestProcessCoordinatorError::LoadedProgramStackInvalid);
        }
        let process_id = self.manager.process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self.process_indices.get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        {
            let record = self.processes[slot].as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            let memory = record.session.address_space_mut()
                .ok_or(GuestProcessCoordinatorError::Process(GuestProcessError::InvalidState))?;
            memory.map(
                stack_base,
                stack_size,
                crate::guest_memory::Permissions::READ_WRITE,
                None,
            ).map_err(|_| GuestProcessCoordinatorError::LoadedProgramStackInvalid)?;
        }
        match self.initialize_loaded_program_main_thread(
            token, loaded, expected_program_id, stack_base, stack_size,
        ) {
            Ok(thread) => Ok(thread),
            Err(error) => {
                let rollback = self.processes[slot].as_mut()
                    .and_then(|record| record.session.address_space_mut())
                    .ok_or(GuestProcessCoordinatorError::InvariantFailure)?
                    .unmap(stack_base);
                if rollback.is_err() {
                    Err(GuestProcessCoordinatorError::InvariantFailure)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn initialize_loaded_program_main_thread(
        &mut self,
        token: &GuestProcessToken,
        loaded: &LoadedAuthenticatedProgramNso,
        expected_program_id: u64,
        stack_base: u64,
        stack_size: usize,
    ) -> Result<GuestCreatedThread, GuestProcessCoordinatorError> {
        let policy = AuthenticatedGuestMainThreadPolicy::from_authenticated_npdm(
            &loaded.npdm,
            expected_program_id,
        )
        .map_err(GuestProcessCoordinatorError::AuthenticatedMainThreadPolicy)?;

        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;

        {
            let record = self.processes[slot]
                .as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            if self.manager.process_state(process_id)
                == Some(GuestProcessManagerState::Exited)
            {
                return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
            }
            if record.session.thread_count() != 0 {
                return Err(GuestProcessCoordinatorError::Process(
                    GuestProcessError::InvalidState,
                ));
            }
            let memory = record
                .session
                .address_space()
                .ok_or(GuestProcessCoordinatorError::Process(
                    GuestProcessError::InvalidState,
                ))?;
            let mut previous_module_end = None;
            for module in loaded.modules() {
                if module.image_size == 0 {
                    return Err(GuestProcessCoordinatorError::LoadedProgramImageRangeInvalid);
                }
                let module_end = module.module_base
                    .checked_add(module.image_size)
                    .ok_or(GuestProcessCoordinatorError::LoadedProgramImageRangeInvalid)?;
                if module.text_address < module.module_base
                    || module.text_address >= module_end
                    || previous_module_end.is_some_and(|previous_end| {
                        module.module_base < previous_end
                    })
                {
                    return Err(GuestProcessCoordinatorError::LoadedProgramImageRangeInvalid);
                }
                if !memory.validate_execute(module.text_address, 4) {
                    return Err(GuestProcessCoordinatorError::LoadedProgramEntryInvalid);
                }
                previous_module_end = Some(module_end);
            }
            let stack_size_u64 = u64::try_from(stack_size)
                .map_err(|_| GuestProcessCoordinatorError::LoadedProgramStackInvalid)?;
            let stack_top = stack_base
                .checked_add(stack_size_u64)
                .ok_or(GuestProcessCoordinatorError::LoadedProgramStackInvalid)?;
            let stack_overlaps_module = loaded.modules().any(|module| {
                module.module_base.checked_add(module.image_size).map_or(
                    true,
                    |module_end| stack_base < module_end && stack_top > module.module_base,
                )
            });
            if stack_size < 16
                || stack_base % crate::guest_memory::PAGE_SIZE as u64 != 0
                || stack_size % crate::guest_memory::PAGE_SIZE != 0
                || stack_top & 0xF != 0
                || !memory.validate_write(stack_base, stack_size)
                || stack_overlaps_module
            {
                return Err(GuestProcessCoordinatorError::LoadedProgramStackInvalid);
            }
            match record.session.state() {
                GuestProcessState::Created | GuestProcessState::Loading => {
                    if record
                        .session
                        .authenticated_program_id()
                        .is_some_and(|bound| bound != expected_program_id)
                    {
                        return Err(GuestProcessCoordinatorError::AuthenticatedProgramMismatch);
                    }
                }
                GuestProcessState::Ready => {
                    if record.session.authenticated_program_id() != Some(expected_program_id)
                        || record.main_thread_policy != Some(policy)
                    {
                        return Err(GuestProcessCoordinatorError::AuthenticatedProgramMismatch);
                    }
                }
                _ => {
                    return Err(GuestProcessCoordinatorError::Process(
                        GuestProcessError::InvalidState,
                    ));
                }
            }
        }

        let already_bound = self.processes[slot]
            .as_ref()
            .is_some_and(|record| {
                record.session.authenticated_program_id() == Some(expected_program_id)
                    && record.main_thread_policy == Some(policy)
            });
        if !already_bound {
            self.bind_authenticated_program_metadata(
                token,
                &loaded.npdm,
                expected_program_id,
            )?;
        }

        let state = self
            .processes[slot]
            .as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?
            .session
            .state();
        if state == GuestProcessState::Created || state == GuestProcessState::Loading {
            self.with_process_mut(token, |session, _, _| {
                if session.state() == GuestProcessState::Created {
                    session
                        .begin_loading()
                        .map_err(GuestProcessCoordinatorError::Process)?;
                }
                session
                    .finish_loading()
                    .map_err(GuestProcessCoordinatorError::Process)?;
                Ok::<(), GuestProcessCoordinatorError>(())
            })??;
        }

        self.create_main_thread(
            token,
            GUEST_MAIN_THREAD_ID,
            A64State {
                pc: loaded.module.text_address,
                sp: stack_base
                    .checked_add(u64::try_from(stack_size).map_err(|_| {
                        GuestProcessCoordinatorError::LoadedProgramStackInvalid
                    })?)
                    .ok_or(GuestProcessCoordinatorError::LoadedProgramStackInvalid)?,
                ..A64State::default()
            },
        )
    }

    /// Create and queue the process's initial Ready thread using authenticated
    /// NPDM main priority/default core. The caller supplies a context already
    /// constructed by the verified program loader, including its executable
    /// entry PC and mapped stack. Resource creation and scheduler admission are
    /// one coordinator transaction: failed admission retires the unscheduled
    /// thread's typed handle, TLR and processor slot.
    pub fn create_main_thread(
        &mut self,
        token: &GuestProcessToken,
        thread_id: u64,
        initial_context: A64State,
    ) -> Result<GuestCreatedThread, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot]
            .as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let policy = record
            .main_thread_policy
            .ok_or(GuestProcessCoordinatorError::MissingAuthenticatedMainThreadPolicy)?;
        if record.session.authenticated_program_id() != Some(policy.program_id()) {
            return Err(GuestProcessCoordinatorError::AuthenticatedProgramMismatch);
        }
        if self.manager.process_state(process_id)
            == Some(GuestProcessManagerState::Exited)
        {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }

        let created = record.thread_resources.create_main_thread(
            &mut record.session,
            thread_id,
            initial_context,
            policy.priority(),
            policy.ideal_core(),
        )?;
        match record.scheduler.enqueue_ready_thread(&record.session, thread_id) {
            EnqueueResult::Queued => {}
            failure => {
                record.thread_resources.rollback_ready_thread(
                    &mut record.session,
                    thread_id,
                    created.handle,
                )?;
                return Err(GuestProcessCoordinatorError::SchedulerAdmission(failure));
            }
        }
        self.synchronize_lifecycle()?;
        Ok(created)
    }

    /// Execute guest CPU, process/thread SVCs and synchronization SVCs while
    /// retaining one resource manager for the lifetime of this process.
    ///
    /// Thread creation is enabled only with an opaque policy derived from
    /// authenticated NPDM for the same program and a caller-supplied secure
    /// entropy source. Missing or mismatched authenticated metadata fails
    /// closed before the guest scheduler is advanced.
    pub fn run_next_slice_with_thread_services(
        &mut self,
        token: &GuestProcessToken,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        policy: AuthenticatedGuestThreadCreatePolicy,
        entropy: &mut dyn GuestThreadEntropySource,
    ) -> Result<GuestSchedulerStep, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;

        if self.manager.process_state(process_id)
            == Some(GuestProcessManagerState::Exited)
        {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }

        let step = {
            let record = self.processes[slot]
                .as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            if record.session.authenticated_program_id() != Some(policy.program_id()) {
                return Err(GuestProcessCoordinatorError::AuthenticatedProgramMismatch);
            }
            let mut thread_services = GuestThreadSvcRuntime::new(
                &mut record.thread_resources,
                policy,
                entropy,
            );
            record.scheduler.run_next_slice_with_thread_and_sync_services(
                &mut record.session,
                instruction_budget,
                dispatcher,
                &mut thread_services,
                &mut record.sync_runtime,
            )
        };
        self.synchronize_lifecycle()?;
        Ok(step)
    }

    /// Run the authenticated title with per-process Horizon IPC/HID state.
    /// Input publication writes only changed HID ring samples into mapped
    /// guest memory; Android event dispatch never acquires this process lock.
    pub fn run_next_slice_with_thread_sync_and_ipc_services(
        &mut self,
        token: &GuestProcessToken,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
        policy: AuthenticatedGuestThreadCreatePolicy,
        entropy: &mut dyn GuestThreadEntropySource,
        input_snapshot: &HidInputSnapshot,
    ) -> Result<GuestSchedulerStep, GuestProcessCoordinatorError> {
        let process_id = self.manager.process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self.process_indices.get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        if self.manager.process_state(process_id) == Some(GuestProcessManagerState::Exited) {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }

        let step = {
            let record = self.processes[slot].as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            if record.session.authenticated_program_id() != Some(policy.program_id()) {
                return Err(GuestProcessCoordinatorError::AuthenticatedProgramMismatch);
            }
            record.ipc_runtime
                .publish_input(
                    &mut record.session,
                    input_snapshot,
                )
                .map_err(GuestProcessCoordinatorError::Ipc)?;
            let mut thread_services = GuestThreadSvcRuntime::new(
                &mut record.thread_resources,
                policy,
                entropy,
            );
            record.scheduler.run_next_slice_with_thread_sync_and_ipc_services(
                &mut record.session,
                instruction_budget,
                dispatcher,
                &mut thread_services,
                &mut record.sync_runtime,
                &mut record.ipc_runtime,
                &mut record.gpu_memory_map,
                &mut record.maxwell_command_processor,
            )
        };
        self.synchronize_lifecycle()?;
        Ok(step)
    }

    pub fn nvdrv_open(
        &mut self,
        token: &GuestProcessToken,
        device: NvDrvDevice,
    ) -> Result<u32, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.ipc_runtime.nvdrv_open(device)?)
    }

    pub fn nvdrv_ioctl(
        &mut self,
        token: &GuestProcessToken,
        fd: u32,
        command: u32,
        input: &[u8],
    ) -> Result<NvDrvReply, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let mut memory = ProcessNvDrvMemoryApi::new(
            &record.session,
            &mut record.gpu_memory_map,
            &mut record.maxwell_command_processor,
        );
        Ok(record.ipc_runtime.nvdrv_ioctl(fd, command, input, &mut memory))
    }

    pub fn nvdrv_ioctl2(
        &mut self,
        token: &GuestProcessToken,
        fd: u32,
        command: u32,
        input: &[u8],
        inline_input: &[u8],
    ) -> Result<NvDrvReply, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let mut memory = ProcessNvDrvMemoryApi::new(
            &record.session,
            &mut record.gpu_memory_map,
            &mut record.maxwell_command_processor,
        );
        Ok(record.ipc_runtime.nvdrv_ioctl2(
            fd, command, input, inline_input, &mut memory,
        ))
    }

    pub fn nvdrv_close(
        &mut self,
        token: &GuestProcessToken,
        fd: u32,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let mut memory = ProcessNvDrvMemoryApi::new(
            &record.session,
            &mut record.gpu_memory_map,
            &mut record.maxwell_command_processor,
        );
        record.ipc_runtime.nvdrv_close(fd, &mut memory)?;
        Ok(())
    }

    pub fn thread_resource_snapshot(
        &self,
        token: &GuestProcessToken,
    ) -> Result<GuestThreadResourceSnapshot, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot]
            .as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(GuestThreadResourceSnapshot {
            processor_slots_in_use: record.thread_resources.processor_slots_in_use(),
            thread_local_regions: record.thread_resources.thread_local_region_count(),
            pending_tlr_releases: record.thread_resources.pending_tlr_release_count(),
        })
    }

    /// Release only cached, unmapped guest backing pages after a host memory
    /// pressure notification. The process-owned address space remains intact.
    pub fn trim_cached_guest_memory(
        &mut self,
        token: &GuestProcessToken,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, _, _| {
            let memory = session.address_space_mut().ok_or(
                GuestProcessCoordinatorError::Process(
                    GuestProcessError::AddressSpaceNotOwned,
                ),
            )?;
            Ok::<u64, GuestProcessCoordinatorError>(
                memory.trim_cached_backing_pages(),
            )
        })?
    }

    /// Adjust the backing ceiling of one live process without evicting pages.
    /// The request is serialized with CPU slices and may not exceed launch cap.
    pub fn set_guest_memory_backing_budget(
        &mut self,
        token: &GuestProcessToken,
        requested_bytes: u64,
    ) -> Result<(u64, u64, u64), GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, _, _| {
            let memory = session.address_space_mut().ok_or(
                GuestProcessCoordinatorError::Process(
                    GuestProcessError::AddressSpaceNotOwned,
                ),
            )?;
            Ok::<(u64, u64, u64), GuestProcessCoordinatorError>(
                memory.set_backing_budget_limit(requested_bytes),
            )
        })?
    }

    /// Read a bounded, readable range from one exact process-owned guest
    /// address space and return its region-scoped write revision. The read and
    /// revision are captured together under the coordinator's single-owner path.
    pub fn read_guest_memory_with_revision(
        &self,
        token: &GuestProcessToken,
        guest_address: u64,
        output: &mut [u8],
    ) -> Result<u64, GuestProcessCoordinatorError> {
        if output.is_empty() {
            return Err(GuestProcessCoordinatorError::Memory(MemoryError::InvalidInput));
        }
        let process_id = self.manager.process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        if self.manager.process_state(process_id) == Some(GuestProcessManagerState::Exited) {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }
        let slot = *self.process_indices.get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(memory.read_with_revision(guest_address, output)?)
    }

    /// Return the current region-scoped revision for a readable guest range
    /// without copying its contents. The same single-region rule is enforced.
    pub fn guest_memory_is_uncached(
        &self,
        token: &GuestProcessToken,
        guest_address: u64,
        length: usize,
    ) -> Result<bool, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(memory.is_uncached_gpu_range(guest_address, length)?)
    }

    pub fn guest_memory_revision(
        &self,
        token: &GuestProcessToken,
        guest_address: u64,
        length: usize,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        if length == 0 {
            return Err(GuestProcessCoordinatorError::Memory(MemoryError::InvalidInput));
        }
        let process_id = self.manager.process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        if self.manager.process_state(process_id) == Some(GuestProcessManagerState::Exited) {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }
        let slot = *self.process_indices.get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(memory.read_revision(guest_address, length)?)
    }

    fn process_slot_for_token(
        &self,
        token: &GuestProcessToken,
    ) -> Result<usize, GuestProcessCoordinatorError> {
        let process_id = self.manager.process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        if self.manager.process_state(process_id) == Some(GuestProcessManagerState::Exited) {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }
        self.process_indices.get(&process_id).copied()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)
    }

    pub fn add_guest_gpu_va_region(
        &mut self,
        token: &GuestProcessToken,
        base: u64,
        page_size: u32,
        page_count: u64,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.add_va_region(base, page_size, page_count)?;
        Ok(())
    }

    pub fn add_guest_gpu_va_regions(
        &mut self,
        token: &GuestProcessToken,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.add_va_regions(regions)?;
        Ok(())
    }

    pub fn reserve_guest_gpu_va(
        &self,
        token: &GuestProcessToken,
        pages: u64,
        page_size: u32,
        alignment: u64,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.gpu_memory_map.reserve_gpu_va(pages, page_size, alignment)?)
    }

    pub fn reserve_guest_gpu_va_at(
        &self,
        token: &GuestProcessToken,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.gpu_memory_map.reserve_gpu_va_at(gpu_va, pages, page_size)?)
    }

    pub fn guest_gpu_va_reservation_contains(
        &self,
        token: &GuestProcessToken,
        gpu_va: u64,
        byte_len: u64,
        page_size: u32,
    ) -> Result<bool, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.gpu_memory_map.contains_gpu_va_reservation(
            gpu_va, byte_len, page_size,
        ))
    }

    pub fn free_guest_gpu_va(
        &self,
        token: &GuestProcessToken,
        gpu_va: u64,
        pages: u64,
        page_size: u32,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.free_gpu_va(gpu_va, pages, page_size)?;
        Ok(())
    }

    pub fn free_guest_gpu_va_batch(
        &mut self,
        token: &GuestProcessToken,
        spaces: &[(u64, u64, u32)],
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.free_gpu_va_batch(spaces)?;
        Ok(())
    }

    pub fn remove_guest_gpu_va_regions(
        &mut self,
        token: &GuestProcessToken,
        regions: &[(u64, u32, u64)],
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.remove_va_regions(regions)?;
        Ok(())
    }

    pub fn register_guest_gpu_memory(
        &mut self,
        token: &GuestProcessToken,
        memory_handle: u32,
        guest_cpu_base: u64,
        byte_len: u64,
        access: crate::parallel_runtime_contracts::ResourceAccess,
    ) -> Result<GuestGpuMemoryObjectIdentity, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        // Register validates the entire logical range for CPU read permission
        // before publishing the handle/generation into the process GPU map.
        let mut map = core::mem::take(&mut record.gpu_memory_map);
        let result = map.register_guest_memory(
            memory_handle, guest_cpu_base, byte_len, access, memory,
        );
        record.gpu_memory_map = map;
        Ok(result?)
    }

    pub fn map_guest_gpu_buffer(
        &mut self,
        token: &GuestProcessToken,
        identity: GuestGpuMemoryObjectIdentity,
        buffer_offset: u64,
        mapping_size: u64,
        gpu_va: u64,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.map_buffer_at(identity, buffer_offset, mapping_size, gpu_va)?;
        Ok(())
    }

    pub fn unmap_guest_gpu_buffer(
        &mut self,
        token: &GuestProcessToken,
        gpu_va: u64,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.unmap_buffer(gpu_va)?;
        Ok(())
    }

    pub fn unregister_guest_gpu_memory(
        &mut self,
        token: &GuestProcessToken,
        identity: GuestGpuMemoryObjectIdentity,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.gpu_memory_map.unregister_guest_memory(identity)?;
        Ok(())
    }

    pub fn read_guest_gpu_memory_with_revision(
        &self,
        token: &GuestProcessToken,
        guest_gpu_va: u64,
        output: &mut [u8],
    ) -> Result<u64, GuestProcessCoordinatorError> {
        if output.is_empty() {
            return Err(GuestProcessCoordinatorError::GpuMemoryMap(
                GuestGpuMemoryMapError::InvalidArgument,
            ));
        }
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(record.gpu_memory_map.read_with_revision(memory, guest_gpu_va, output)?)
    }

    pub fn guest_gpu_memory_readable_contiguous_extent(
        &self,
        token: &GuestProcessToken,
        guest_gpu_va: u64,
    ) -> Result<(crate::guest_gpu_memory_map::GuestGpuBufferIdentity, u64), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.gpu_memory_map.readable_contiguous_extent(guest_gpu_va)?)
    }

    pub fn guest_gpu_memory_revision(
        &self,
        token: &GuestProcessToken,
        guest_gpu_va: u64,
        byte_len: usize,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        if byte_len == 0 {
            return Err(GuestProcessCoordinatorError::GpuMemoryMap(
                GuestGpuMemoryMapError::InvalidArgument,
            ));
        }
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(record.gpu_memory_map.read_revision(memory, guest_gpu_va, byte_len)?)
    }

    pub fn guest_gpu_memory_identity_and_revision(
        &self,
        token: &GuestProcessToken,
        guest_gpu_va: u64,
        byte_len: usize,
    ) -> Result<(crate::guest_gpu_memory_map::GuestGpuBufferIdentity, u64), GuestProcessCoordinatorError> {
        if byte_len == 0 {
            return Err(GuestProcessCoordinatorError::GpuMemoryMap(
                GuestGpuMemoryMapError::InvalidArgument,
            ));
        }
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(record.gpu_memory_map.read_revision_with_identity(
            memory, guest_gpu_va, byte_len,
        )?)
    }

    pub fn read_guest_gpu_memory_with_expected_identity(
        &self,
        token: &GuestProcessToken,
        guest_gpu_va: u64,
        expected: crate::guest_gpu_memory_map::GuestGpuBufferIdentity,
        output: &mut [u8],
    ) -> Result<u64, GuestProcessCoordinatorError> {
        if output.is_empty() {
            return Err(GuestProcessCoordinatorError::GpuMemoryMap(
                GuestGpuMemoryMapError::InvalidArgument,
            ));
        }
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let memory = record.session.address_space()
            .ok_or(GuestProcessCoordinatorError::Process(
                GuestProcessError::AddressSpaceNotOwned,
            ))?;
        Ok(record.gpu_memory_map.read_with_expected_identity_and_revision(
            memory, guest_gpu_va, expected, output,
        )?)
    }

    /// Decode one guest FIFO_DMA pushbuffer into process-owned B197 draw and
    /// render state. The returned writes remain ordered for the subsequent
    /// GPU-method/launch decoder. This does not imply that unknown methods are
    /// supported; they remain explicitly counted as unhandled.
    pub fn process_maxwell_pushbuffer<'a>(
        &'a mut self,
        token: &GuestProcessToken,
        words: &[u32],
    ) -> Result<MaxwellCommandBatch<'a>, GuestProcessCoordinatorError> {
        self.process_maxwell_pushbuffer_segments(token, &[words])
    }

    pub fn process_maxwell_pushbuffer_segments<'a>(
        &'a mut self,
        token: &GuestProcessToken,
        segments: &[&[u32]],
    ) -> Result<MaxwellCommandBatch<'a>, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.maxwell_command_processor.process_pushbuffer_segments(segments)?)
    }

    /// Read-only access to the process-owned command-state snapshot.
    pub fn maxwell_command_processor_state(
        &self,
        token: &GuestProcessToken,
    ) -> Result<&MaxwellCommandProcessorState, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(&record.maxwell_command_processor)
    }

    /// Transfer validated guest draw snapshots out of the process-owned
    /// command processor. Only draw events are consumed; register state and
    /// GPU memory ownership remain attached to this process.
    pub fn take_maxwell_draw_events(
        &mut self,
        token: &GuestProcessToken,
    ) -> Result<Vec<MaxwellDrawEvent>, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.maxwell_command_processor.take_draw_events())
    }

    pub fn nvdrv_syncpoint_read(
        &self,
        token: &GuestProcessToken,
        id: u32,
    ) -> Result<u32, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.ipc_runtime.nvdrv_syncpoint_read(id)
            .map_err(|_| GuestProcessCoordinatorError::NvDrv(crate::nvdrv::NvDrvError::InvalidArgument))
    }

    pub fn nvdrv_syncpoint_read_max(
        &self,
        token: &GuestProcessToken,
        id: u32,
    ) -> Result<u32, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.ipc_runtime.nvdrv_syncpoint_read_max(id)
            .map_err(|_| GuestProcessCoordinatorError::NvDrv(crate::nvdrv::NvDrvError::InvalidArgument))
    }

    pub fn pending_gpu_submission_count(
        &self,
        token: &GuestProcessToken,
    ) -> Result<usize, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.ipc_runtime.nvdrv_pending_gpu_submission_count())
    }

    pub fn take_pending_gpu_submission_ids(
        &mut self,
        token: &GuestProcessToken,
    ) -> Result<Vec<u64>, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(record.ipc_runtime.nvdrv_take_pending_gpu_submission_ids())
    }

    pub fn complete_gpu_submission(
        &mut self,
        token: &GuestProcessToken,
        submission_id: u64,
    ) -> Result<Vec<crate::nvhost_syncpoint::NvHostFence>, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let ManagedGuestProcess { session, sync_runtime, ipc_runtime, .. } = record.as_mut();
        ipc_runtime.nvdrv_complete_gpu_submission(session, sync_runtime, submission_id)
            .map_err(|_| GuestProcessCoordinatorError::NvDrv(crate::nvdrv::NvDrvError::InvalidState))
    }

    pub fn fail_gpu_submission(
        &mut self,
        token: &GuestProcessToken,
        submission_id: u64,
    ) -> Result<usize, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.ipc_runtime.nvdrv_fail_gpu_submission(submission_id)
            .map_err(GuestProcessCoordinatorError::NvDrv)
    }

    /// Capture one Maxwell shader launch from this exact process's GPU VA
    /// space. The caller supplies real Maxwell registers from the command
    /// processor; AArch64 guest thread registers are a different register file.
    pub fn create_maxwell_shader_execution_context(
        &mut self,
        token: &GuestProcessToken,
        input: MaxwellShaderExecutionContextInput<'_>,
    ) -> Result<u64, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        if record.maxwell_shader_contexts.len() >= MAXIMUM_MAXWELL_SHADER_CONTEXTS_PER_PROCESS {
            return Err(MaxwellShaderExecutionContextError::ContextLimitExceeded.into());
        }
        record.maxwell_shader_contexts.try_reserve(1)
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        if input.program_byte_len > crate::maxwell_shader_execution_context::MAXIMUM_MAXWELL_SHADER_PROGRAM_IMAGE_BYTES {
            return Err(MaxwellShaderExecutionContextError::ProgramTooLarge.into());
        }
        if input.program_byte_len == 0
            || input.program_gpu_va.checked_add(input.program_byte_len as u64).is_none()
        {
            return Err(MaxwellShaderExecutionContextError::InvalidProgramRange.into());
        }
        if input.resources.len() > crate::maxwell_shader_execution_context::MAXIMUM_MAXWELL_SHADER_RESOURCE_BINDINGS {
            return Err(MaxwellShaderExecutionContextError::TooManyResourceBindings.into());
        }
        for range in input.resources {
            if range.byte_len == 0 || range.gpu_va.checked_add(range.byte_len as u64).is_none() {
                return Err(MaxwellShaderExecutionContextError::InvalidResourceRange.into());
            }
            if range.access != crate::parallel_runtime_contracts::ResourceAccess::ReadOnly {
                return Err(MaxwellShaderExecutionContextError::UnsupportedResourceAccess.into());
            }
        }
        let context_id = record.next_maxwell_shader_context_id;
        if context_id == 0 {
            return Err(GuestProcessCoordinatorError::OutOfResource);
        }
        let memory = record.session.address_space().ok_or(
            GuestProcessCoordinatorError::Process(GuestProcessError::AddressSpaceNotOwned),
        )?;
        let mut program_image = Vec::new();
        program_image.try_reserve_exact(input.program_byte_len)
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        program_image.resize(input.program_byte_len, 0);
        let (program_mapping, program_revision) = record.gpu_memory_map
            .read_with_identity_and_revision(memory, input.program_gpu_va, &mut program_image)?;

        let mut resources = Vec::new();
        resources.try_reserve_exact(input.resources.len())
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        for range in input.resources {
            let (identity, content_revision) = record.gpu_memory_map
                .read_revision_with_identity(memory, range.gpu_va, range.byte_len)?;
            resources.push(MaxwellShaderResourceBinding {
                gpu_va: range.gpu_va,
                byte_len: range.byte_len as u64,
                identity,
                content_revision,
                access: range.access,
            });
        }
        let context = MaxwellShaderExecutionContext::new(
            context_id,
            record.process_id,
            record.session.process_object_generation(),
            &input,
            program_image,
            program_mapping,
            program_revision,
            resources,
        )?;
        record.maxwell_shader_contexts.insert(context_id, context);
        record.next_maxwell_shader_context_id = context_id.checked_add(1).unwrap_or(0);
        Ok(context_id)
    }

    /// Return the context only if its shader and all bound input mappings keep
    /// the exact allocation generations and content revisions it captured.
    pub fn maxwell_shader_execution_context(
        &self,
        token: &GuestProcessToken,
        context_id: u64,
    ) -> Result<&MaxwellShaderExecutionContext, GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let context = record.maxwell_shader_contexts.get(&context_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        if context.owner_process_id() != record.process_id
            || context.address_space_generation() != record.session.process_object_generation()
        {
            return Err(MaxwellShaderExecutionContextError::StaleOwner.into());
        }
        let memory = record.session.address_space().ok_or(
            GuestProcessCoordinatorError::Process(GuestProcessError::AddressSpaceNotOwned),
        )?;
        let (program_mapping, program_revision) = record.gpu_memory_map
            .read_revision_with_identity(memory, context.program_gpu_va(), context.program_image().len())?;
        if program_mapping != context.program_mapping()
            || program_revision != context.program_revision()
        {
            return Err(MaxwellShaderExecutionContextError::StaleProgramMapping.into());
        }
        for binding in context.resources() {
            let (identity, revision) = record.gpu_memory_map
                .read_revision_with_identity(memory, binding.gpu_va, binding.byte_len as usize)?;
            if identity != binding.identity || revision != binding.content_revision {
                return Err(MaxwellShaderExecutionContextError::StaleResourceMapping.into());
            }
        }
        Ok(context)
    }

    /// Commit GPR state read back from a completed Vulkan dispatch. Revalidate
    /// the process owner, source shader mapping and resource revisions before
    /// mutating the retained register snapshot.
    pub fn update_maxwell_shader_execution_context_gprs(
        &mut self,
        token: &GuestProcessToken,
        context_id: u64,
        updated_gprs: &[u32],
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        {
            let record = self.processes[slot].as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            let context = record.maxwell_shader_contexts.get(&context_id)
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            if context.owner_process_id() != record.process_id
                || context.address_space_generation() != record.session.process_object_generation()
            {
                return Err(MaxwellShaderExecutionContextError::StaleOwner.into());
            }
            if updated_gprs.len() != context.gpr_soa().len() {
                return Err(MaxwellShaderExecutionContextError::GprPlaneSizeMismatch.into());
            }
            let memory = record.session.address_space().ok_or(
                GuestProcessCoordinatorError::Process(GuestProcessError::AddressSpaceNotOwned),
            )?;
            let (program_mapping, program_revision) = record.gpu_memory_map
                .read_revision_with_identity(memory, context.program_gpu_va(), context.program_image().len())?;
            if program_mapping != context.program_mapping()
                || program_revision != context.program_revision()
            {
                return Err(MaxwellShaderExecutionContextError::StaleProgramMapping.into());
            }
            for binding in context.resources() {
                let (identity, revision) = record.gpu_memory_map
                    .read_revision_with_identity(memory, binding.gpu_va, binding.byte_len as usize)?;
                if identity != binding.identity || revision != binding.content_revision {
                    return Err(MaxwellShaderExecutionContextError::StaleResourceMapping.into());
                }
            }
        }
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.maxwell_shader_contexts.get_mut(&context_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?
            .replace_gpr_soa(updated_gprs)?;
        Ok(())
    }

    pub fn remove_maxwell_shader_execution_context(
        &mut self,
        token: &GuestProcessToken,
        context_id: u64,
    ) -> Result<(), GuestProcessCoordinatorError> {
        let slot = self.process_slot_for_token(token)?;
        let record = self.processes[slot].as_mut()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        record.maxwell_shader_contexts.remove(&context_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        Ok(())
    }

    /// Import a process wait handle into one guest process from another.
    ///
    /// Each importer/target/generation tuple gets one subscription even if the
    /// guest duplicates the returned handle. A handle imported after the
    /// target has already started or exited is initialized from that state.
    pub fn import_process_wait_handle(
        &mut self,
        waiter_token: &GuestProcessToken,
        target_token: &GuestProcessToken,
    ) -> Result<GuestHandle, GuestProcessCoordinatorError> {
        let waiter_id = self
            .manager
            .process_id_for_token(waiter_token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let target_id = self
            .manager
            .process_id_for_token(target_token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        if waiter_id == target_id {
            return Err(GuestProcessCoordinatorError::SelfProcessWaitUnsupported);
        }

        let waiter_index = *self
            .process_indices
            .get(&waiter_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let target_index = *self
            .process_indices
            .get(&target_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;

        let target_record = self.processes[target_index]
            .as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        let target_generation = target_record.session.process_object_generation();
        if target_generation == 0 {
            return Err(GuestProcessCoordinatorError::Process(
                GuestProcessError::InvalidProcessId,
            ));
        }
        let target_started = target_record.session.has_started();
        let target_terminal = Self::is_terminal(target_record.session.state());

        let subscription_exists = self.subscriptions.iter().any(|subscription| {
            subscription.waiter_process_id == waiter_id
                && subscription.target_process_id == target_id
                && subscription.target_generation == target_generation
        });
        if !subscription_exists {
            self.subscriptions
                .try_reserve(1)
                .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        }

        let handle = if waiter_index < target_index {
            let (before_target, target_and_after) =
                self.processes.split_at_mut(target_index);
            let waiter = before_target[waiter_index]
                .as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            let target = target_and_after[0]
                .as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            waiter
                .sync_runtime
                .register_process_wait_handle(&mut waiter.session, &target.session)?
        } else {
            let (before_waiter, waiter_and_after) =
                self.processes.split_at_mut(waiter_index);
            let target = before_waiter[target_index]
                .as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            let waiter = waiter_and_after[0]
                .as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            waiter
                .sync_runtime
                .register_process_wait_handle(&mut waiter.session, &target.session)?
        };

        if !subscription_exists {
            self.subscriptions.push(ProcessWaitSubscription {
                waiter_process_id: waiter_id,
                target_process_id: target_id,
                target_generation,
                // The runtime seeds these flags from the target snapshot.
                start_notified: target_started,
                terminal_notified: target_terminal,
            });
        }
        Ok(handle)
    }

    /// Admit one Ready guest thread into this process's FIFO scheduler.
    ///
    /// The manager-scoped token is resolved before queue admission. The process
    /// scheduler remains private to this coordinator and cannot be accidentally
    /// paired with another process session.
    pub fn enqueue_ready_thread(
        &mut self,
        token: &GuestProcessToken,
        thread_id: u64,
    ) -> Result<EnqueueResult, GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, scheduler, _| {
            scheduler.enqueue_ready_thread(session, thread_id)
        })
    }

    /// Execute at most one bounded AArch64 interpreter slice for this process.
    ///
    /// This path deliberately surfaces real SVCs as kernel-service boundaries;
    /// use one of the dispatch variants below when the caller has an evidence-
    /// backed service dispatcher. Process lifecycle reconciliation and imported
    /// process-wait notification fan-out happen before this method returns.
    pub fn run_next_slice(
        &mut self,
        token: &GuestProcessToken,
        instruction_budget: u64,
    ) -> Result<GuestSchedulerStep, GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, scheduler, _| {
            scheduler.run_next_slice(session, instruction_budget)
        })
    }

    /// Execute one slice with the caller's verified generic Horizon SVC
    /// dispatcher. This includes the source-verified ExitProcess/ExitThread
    /// handlers when registered through register_core_guest_svc_handlers.
    pub fn run_next_slice_with_services(
        &mut self,
        token: &GuestProcessToken,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
    ) -> Result<GuestSchedulerStep, GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, scheduler, _| {
            scheduler.run_next_slice_with_services(
                session,
                instruction_budget,
                dispatcher,
            )
        })
    }

    /// Execute one slice with verified SVC dispatch and this process's owned
    /// Rust synchronization runtime. Wait completions are drained by the
    /// scheduler before the next guest slice; process start/terminal callbacks
    /// are reconciled by the coordinator after each turn.
    pub fn run_next_slice_with_sync_services(
        &mut self,
        token: &GuestProcessToken,
        instruction_budget: u64,
        dispatcher: &GuestSvcDispatcher,
    ) -> Result<GuestSchedulerStep, GuestProcessCoordinatorError> {
        self.with_process_mut(token, |session, scheduler, sync_runtime| {
            scheduler.run_next_slice_with_sync_services(
                session,
                instruction_budget,
                dispatcher,
                sync_runtime,
            )
        })
    }

    /// Run a bounded operation on one process's session, scheduler and sync
    /// runtime. Lifecycle notifications are reconciled after the operation.
    ///
    /// This method is crate-visible so the Rust execution loop is the
    /// controlled mutation path; live sessions must not be reset in the
    /// operation closure.
    pub(crate) fn with_process_mut<R>(
        &mut self,
        token: &GuestProcessToken,
        operation: impl FnOnce(
            &mut GuestProcessSession,
            &mut GuestRoundRobinScheduler,
            &mut GuestSyncRuntime,
        ) -> R,
    ) -> Result<R, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        if self.manager.process_state(process_id)
            == Some(GuestProcessManagerState::Exited)
        {
            return Err(GuestProcessCoordinatorError::ProcessAlreadyTerminal);
        }

        let output = {
            let record = self.processes[slot]
                .as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            operation(
                &mut record.session,
                &mut record.scheduler,
                &mut record.sync_runtime,
            )
        };
        self.synchronize_lifecycle()?;
        Ok(output)
    }

    /// Release a terminal process only after all live importing processes have
    /// received its terminal notification. Existing imported handles retain
    /// their signaled, generation-scoped state after the target is dropped.
    pub fn release_process(
        &mut self,
        token: &mut GuestProcessToken,
    ) -> Result<(), GuestProcessCoordinatorError> {
        self.synchronize_lifecycle()?;
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;

        let record = self.processes[slot]
            .as_ref()
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        if !Self::is_terminal(record.session.state())
            || self.manager.process_state(process_id)
                != Some(GuestProcessManagerState::Exited)
        {
            return Err(GuestProcessCoordinatorError::ProcessNotTerminal);
        }

        if self.subscriptions.iter().any(|subscription| {
            subscription.target_process_id == process_id && !subscription.terminal_notified
        }) {
            return Err(GuestProcessCoordinatorError::NotificationsPending);
        }

        self.free_slots
            .try_reserve(1)
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;

        if record.session.address_space().is_some() {
            let record = self.processes[slot]
                .as_mut()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            // Retire process-owned NvDrv mappings and allocations before the
            // backing guest address space and GPU-VA map are destroyed. On a
            // cleanup error, keep the process memory and manager intact so
            // release can be retried without dangling GPU references.
            {
                let mut memory = ProcessNvDrvMemoryApi::new(
                    &record.session,
                    &mut record.gpu_memory_map,
                    &mut record.maxwell_command_processor,
                );
                record.ipc_runtime.nvdrv_close_all(&mut memory)?;
            }
            if let Some(handle) = record.ipc_runtime.nvdrv_retained_transfer_memory_handle() {
                // The NvDrv service-owned copy alias is closed only after every
                // process-owned driver mapping/allocation has been retired.
                record.session.close_handle(handle)
                    .map_err(GuestProcessCoordinatorError::Process)?;
                record.ipc_runtime.clear_nvdrv_retained_transfer_memory_handle();
            }
            // Native Vulkan snapshots have independent Rust submission/fence
            // leases and are retired by their own owner.
            record.maxwell_shader_contexts.clear();
            record.maxwell_command_processor.clear();
            record.gpu_memory_map.clear();
            // Remove process-owned SM registrations and close their server-port
            // handles before destroying the owner address space.
            record.ipc_runtime.release_process_services(&mut record.session);
            record
                .session
                .release_address_space(process_id)
                .map_err(GuestProcessCoordinatorError::Process)?;
            record
                .thread_resources
                .clear_after_address_space_destroyed(&mut record.session)
                .map_err(GuestProcessCoordinatorError::ThreadResources)?;
        }

        if !self.manager.release_process(token) {
            return Err(GuestProcessCoordinatorError::InvariantFailure);
        }

        self.processes[slot] = None;
        self.process_indices.remove(&process_id);
        self.free_slots.push(slot);
        self.subscriptions.retain(|subscription| {
            subscription.waiter_process_id != process_id
                && subscription.target_process_id != process_id
        });
        Ok(())
    }

    pub fn process_count(&self) -> usize {
        self.manager.process_count()
    }

    pub fn session_state(
        &self,
        token: &GuestProcessToken,
    ) -> Result<GuestProcessState, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        let slot = *self
            .process_indices
            .get(&process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
        self.processes[slot]
            .as_ref()
            .map(|record| record.session.state())
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)
    }

    pub fn manager_state(
        &self,
        token: &GuestProcessToken,
    ) -> Result<GuestProcessManagerState, GuestProcessCoordinatorError> {
        let process_id = self
            .manager
            .process_id_for_token(token)
            .ok_or(GuestProcessCoordinatorError::InvalidToken)?;
        self.manager
            .process_state(process_id)
            .ok_or(GuestProcessCoordinatorError::InvariantFailure)
    }

    fn synchronize_lifecycle(&mut self) -> Result<(), GuestProcessCoordinatorError> {
        // A process becomes Running after its first claimed guest execution
        // thread. A process can also terminate without ever starting.
        for record in self.processes.iter().flatten() {
            let state = self
                .manager
                .process_state(record.process_id)
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            let terminal = Self::is_terminal(record.session.state());
            if terminal {
                if state != GuestProcessManagerState::Exited
                    && !self.manager.terminate_process_id(record.process_id)
                {
                    return Err(GuestProcessCoordinatorError::InvariantFailure);
                }
            } else if record.session.has_started()
                && state == GuestProcessManagerState::Created
                && !self.manager.start_process_id(record.process_id)
            {
                return Err(GuestProcessCoordinatorError::InvariantFailure);
            } else if state == GuestProcessManagerState::Exited {
                return Err(GuestProcessCoordinatorError::InvariantFailure);
            }
        }

        // Discover process-wait objects imported through HIPC as well as
        // those registered through import_process_wait_handle(). Their runtime
        // metadata already contains the target process ID/generation; mirror it
        // into the coordinator's lifecycle fan-out table before notifications.
        let mut discovered_subscriptions = Vec::new();
        for waiter in self.processes.iter().flatten() {
            let waiter_id = waiter.process_id;
            for (target_id, target_generation, start_state, terminal_state)
                in waiter.sync_runtime.process_wait_targets()
            {
                if target_id == waiter_id {
                    continue;
                }
                let Some(target_index) = self.process_indices.get(&target_id).copied() else {
                    // A handle can outlive the manager-owned process registry.
                    // It stays generation-qualified but cannot receive new host
                    // lifecycle notifications until its target is managed.
                    continue;
                };
                let Some(target) = self.processes[target_index].as_ref() else {
                    continue;
                };
                if target.session.process_object_generation() != target_generation {
                    continue;
                }
                let already_registered = self.subscriptions.iter().any(|subscription| {
                    subscription.waiter_process_id == waiter_id
                        && subscription.target_process_id == target_id
                        && subscription.target_generation == target_generation
                }) || discovered_subscriptions.iter().any(|subscription: &ProcessWaitSubscription| {
                    subscription.waiter_process_id == waiter_id
                        && subscription.target_process_id == target_id
                        && subscription.target_generation == target_generation
                });
                if !already_registered {
                    let target_started = target.session.has_started();
                    let target_terminal = Self::is_terminal(target.session.state());
                    discovered_subscriptions.try_reserve(1)
                        .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
                    discovered_subscriptions.push(ProcessWaitSubscription {
                        waiter_process_id: waiter_id,
                        target_process_id: target_id,
                        target_generation,
                        start_notified: target_started && start_state,
                        terminal_notified: target_terminal && terminal_state,
                    });
                }
            }
        }
        self.subscriptions.try_reserve(discovered_subscriptions.len())
            .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
        self.subscriptions.extend(discovered_subscriptions);

        // Notify each imported target/generation once. If the waiter is
        // currently executing, leave the subscription pending until its next
        // coordinated turn returns to Ready. If its handle was closed, retire
        // the subscription; a later import seeds itself from target state.
        let mut index = 0;
        while index < self.subscriptions.len() {
            let subscription = self.subscriptions[index];
            let Some(waiter_index) = self
                .process_indices
                .get(&subscription.waiter_process_id)
                .copied()
            else {
                self.subscriptions.swap_remove(index);
                continue;
            };
            let Some(target_index) = self
                .process_indices
                .get(&subscription.target_process_id)
                .copied()
            else {
                self.subscriptions.swap_remove(index);
                continue;
            };
            if waiter_index == target_index {
                self.subscriptions.swap_remove(index);
                continue;
            }

            let waiter_state = self.processes[waiter_index]
                .as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?
                .session
                .state();
            let target = self.processes[target_index]
                .as_ref()
                .ok_or(GuestProcessCoordinatorError::InvariantFailure)?;
            if target.session.process_object_generation() != subscription.target_generation {
                self.subscriptions.swap_remove(index);
                continue;
            }
            let target_started = target.session.has_started();
            let target_terminal = Self::is_terminal(target.session.state());

            if Self::is_terminal(waiter_state) {
                self.subscriptions.swap_remove(index);
                continue;
            }
            if waiter_state != GuestProcessState::Ready {
                index += 1;
                continue;
            }

            if target_terminal && !subscription.terminal_notified {
                let delivered = Self::notify_process_pair(
                    &mut self.processes,
                    waiter_index,
                    target_index,
                    true,
                );
                if delivered {
                    self.subscriptions[index].terminal_notified = true;
                } else {
                    self.subscriptions.swap_remove(index);
                    continue;
                }
            } else if target_started && !target_terminal && !subscription.start_notified {
                let delivered = Self::notify_process_pair(
                    &mut self.processes,
                    waiter_index,
                    target_index,
                    false,
                );
                if delivered {
                    self.subscriptions[index].start_notified = true;
                } else {
                    self.subscriptions.swap_remove(index);
                    continue;
                }
            }
            index += 1;
        }

        // Remote thread handles carry process generation plus thread
        // incarnation. Resolve them against the managed target process and
        // complete receiver-local waits only after the exact target is terminal.
        let mut terminal_thread_notifications: Vec<(usize, (u64, u64, u64, u64))> =
            Vec::new();
        for (waiter_index, waiter_slot) in self.processes.iter().enumerate() {
            let Some(waiter) = waiter_slot.as_ref() else { continue; };
            if Self::is_terminal(waiter.session.state()) {
                continue;
            }
            let target_iter = waiter.sync_runtime.thread_wait_targets();
            let mut targets = Vec::new();
            targets.try_reserve_exact(target_iter.size_hint().0)
                .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
            targets.extend(target_iter);
            for identity in targets {
                let Some(target_index) = self.process_indices.get(&identity.0).copied() else {
                    continue;
                };
                let Some(target) = self.processes[target_index].as_ref() else {
                    continue;
                };
                let target_terminal = target.session.process_object_generation() != identity.1
                    || Self::is_terminal(target.session.state())
                    || target.session.thread(identity.2).is_none_or(|thread| {
                        thread.incarnation != identity.3
                            || matches!(
                                thread.state,
                                crate::guest_process::GuestThreadState::Exited
                                    | crate::guest_process::GuestThreadState::Faulted
                            )
                    });
                if target_terminal {
                    terminal_thread_notifications.try_reserve(1)
                        .map_err(|_| GuestProcessCoordinatorError::OutOfResource)?;
                    terminal_thread_notifications.push((waiter_index, identity));
                }
            }
        }
        for (waiter_index, identity) in terminal_thread_notifications {
            let Some(waiter) = self.processes[waiter_index].as_mut() else {
                return Err(GuestProcessCoordinatorError::InvariantFailure);
            };
            if waiter.session.state() == GuestProcessState::Ready {
                waiter.sync_runtime.notify_thread_wait_terminal_identity(
                    &waiter.session,
                    identity,
                );
            }
        }
        Ok(())
    }

    fn notify_process_pair(
        processes: &mut [Option<Box<ManagedGuestProcess>>],
        waiter_index: usize,
        target_index: usize,
        terminal: bool,
    ) -> bool {
        if waiter_index < target_index {
            let (before_target, target_and_after) = processes.split_at_mut(target_index);
            let Some(waiter) = before_target[waiter_index].as_mut() else {
                return false;
            };
            let Some(target) = target_and_after[0].as_ref() else {
                return false;
            };
            if terminal {
                waiter
                    .sync_runtime
                    .notify_process_terminal(&waiter.session, &target.session)
            } else {
                waiter
                    .sync_runtime
                    .notify_process_started(&waiter.session, &target.session)
            }
        } else {
            let (before_waiter, waiter_and_after) = processes.split_at_mut(waiter_index);
            let Some(target) = before_waiter[target_index].as_ref() else {
                return false;
            };
            let Some(waiter) = waiter_and_after[0].as_mut() else {
                return false;
            };
            if terminal {
                waiter
                    .sync_runtime
                    .notify_process_terminal(&waiter.session, &target.session)
            } else {
                waiter
                    .sync_runtime
                    .notify_process_started(&waiter.session, &target.session)
            }
        }
    }

    fn is_terminal(state: GuestProcessState) -> bool {
        matches!(state, GuestProcessState::Stopped | GuestProcessState::Faulted)
    }

    pub fn abi_self_check() -> bool {
        GuestProcessManager::abi_self_check()
            && GuestProcessState::Empty as u8 == 0
            && GuestProcessState::Stopped as u8 == 6
            && GuestProcessState::Faulted as u8 == 7
    }
}

#[cfg(test)]
mod fallible_box_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn failed_process_record_allocation_returns_before_constructing_the_record() {
        let constructed = AtomicBool::new(false);
        let result = try_box_with_allocator(
            || {
                constructed.store(true, Ordering::SeqCst);
                7u64
            },
            |_layout| core::ptr::null_mut(),
        );
        assert!(result.is_err());
        assert!(!constructed.load(Ordering::SeqCst));
    }

    #[test]
    fn fallible_process_record_box_owns_and_drops_its_value() {
        use std::sync::atomic::AtomicUsize;
        struct DropProbe(&'static AtomicUsize);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        DROPS.store(0, Ordering::SeqCst);
        let boxed = try_box(|| DropProbe(&DROPS)).unwrap();
        drop(boxed);
        assert_eq!(DROPS.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_process::GuestThreadState;
    use crate::guest_memory::{Permissions, PAGE_SIZE};
    use crate::guest_sync_abi::HorizonSyncSvcId;
    use crate::guest_thread_create::{
        AuthenticatedGuestThreadCreatePolicy, GuestThreadEntropySource,
    };
    use crate::horizon_svc::{
        register_core_guest_svc_handlers, GuestSvcContext, GuestSvcDispatcher,
        GuestSvcDisposition,
    };
    use crate::nso_loader::LoadedNsoModule;

    struct TestThreadEntropy;

    impl GuestThreadEntropySource for TestThreadEntropy {
        fn fill_secure_random(&mut self, output: &mut [u8]) -> Result<(), ()> {
            output.fill(0xA5);
            Ok(())
        }
    }

    fn address_space() -> GuestMemory {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory
            .map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        memory
    }

    fn executable_address_space(instructions: &[u32]) -> GuestMemory {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        let mut code = Vec::with_capacity(instructions.len() * 4);
        for instruction in instructions {
            code.extend_from_slice(&instruction.to_le_bytes());
        }
        memory
            .map(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_EXECUTE,
                Some(&code),
            )
            .unwrap();
        memory
            .map(0x2000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        memory
    }

    fn thread_service_address_space() -> GuestMemory {
        const SVC_CREATE_THREAD: u32 = 0xD400_0101;
        const SVC_START_THREAD: u32 = 0xD400_0121;
        const SVC_EXIT_THREAD: u32 = 0xD400_0141;
        const NOP: u32 = 0xD503_201F;
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;
        let instructions = [
            SVC_CREATE_THREAD,
            SVC_START_THREAD,
            NOP, // child entry point at 0x1008
            SVC_EXIT_THREAD,
            NOP,
            SVC_EXIT_PROCESS,
        ];
        let mut code = Vec::with_capacity(instructions.len() * 4);
        for instruction in instructions {
            code.extend_from_slice(&instruction.to_le_bytes());
        }
        let mut memory = GuestMemory::new((PAGE_SIZE * 16) as u64).unwrap();
        memory
            .map(
                0x1000,
                PAGE_SIZE,
                Permissions::READ_EXECUTE,
                Some(&code),
            )
            .unwrap();
        memory
            .map(0x8000, PAGE_SIZE, Permissions::READ_WRITE, None)
            .unwrap();
        memory
    }

    fn authenticated_test_metadata() -> crate::npdm::AuthenticatedNpdmMetadata {
        let image = crate::npdm::signed_npdm_fixture_for_tests();
        let modulus = crate::npdm::test_npdm_trust_modulus_for_tests();
        crate::npdm::authenticate_npdm_with_trust_modulus_for_tests(&image, &modulus, 0)
            .unwrap()
    }

    fn prepare_executable_process(
        coordinator: &mut GuestProcessSessionCoordinator,
        token: &GuestProcessToken,
        thread_id: u64,
    ) {
        coordinator
            .with_process_mut(token, |session, _, _| {
                session.begin_loading().unwrap();
                session.finish_loading().unwrap();
                let context = A64State {
                    pc: 0x1000,
                    sp: 0x8000,
                    ..A64State::default()
                };
                session
                    .add_thread(thread_id, context, GuestThreadState::Ready, 20, 0)
                    .unwrap();
            })
            .unwrap();
        assert_eq!(
            coordinator.enqueue_ready_thread(token, thread_id),
            Ok(EnqueueResult::Queued)
        );
    }

    fn prepare_process(
        coordinator: &mut GuestProcessSessionCoordinator,
        token: &GuestProcessToken,
        thread_ids: &[u64],
    ) {
        coordinator
            .with_process_mut(token, |session, _, _| {
                session.begin_loading().unwrap();
                session.finish_loading().unwrap();
                for thread_id in thread_ids {
                    session
                        .add_thread(
                            *thread_id,
                            A64State::default(),
                            GuestThreadState::Ready,
                            20,
                            0,
                        )
                        .unwrap();
                }
            })
            .unwrap();
    }

    fn block_on_process(
        coordinator: &mut GuestProcessSessionCoordinator,
        waiter: &GuestProcessToken,
        handle: GuestHandle,
    ) {
        coordinator
            .with_process_mut(waiter, |session, _, runtime| {
                session
                    .address_space_mut()
                    .unwrap()
                    .write(0x1080, &handle.to_le_bytes())
                    .unwrap();
                let mut context = GuestSvcContext {
                    thread_id: 1,
                    x: [0x1020, 0x1080, 1, u64::MAX, 0, 0, 0, 0],
                    ..GuestSvcContext::default()
                };
                let result = runtime
                    .dispatch_event_svc(
                        session,
                        HorizonSyncSvcId::WaitSynchronization as u32,
                        &mut context,
                    )
                    .unwrap();
                assert_eq!(result.disposition, GuestSvcDisposition::Blocked);
                assert_eq!(runtime.pending_wait_count(), 1);
            })
            .unwrap();
    }

    #[test]
    fn title_memory_snapshot_is_permission_checked_and_revisioned() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let process = coordinator.create_process(address_space()).unwrap();
        let mut bytes = [0u8; 4];
        let initial_revision = coordinator
            .read_guest_memory_with_revision(&process, 0x1000, &mut bytes)
            .unwrap();
        assert!(initial_revision > 0);
        assert_eq!(bytes, [0; 4]);

        coordinator.with_process_mut(&process, |session, _, _| {
            session.address_space_mut().unwrap()
                .write(0x1000, &[0x12, 0x34, 0x56, 0x78]).unwrap();
        }).unwrap();

        let revision = coordinator.guest_memory_revision(&process, 0x1000, 4).unwrap();
        assert!(revision > initial_revision);
        let snapshot_revision = coordinator
            .read_guest_memory_with_revision(&process, 0x1000, &mut bytes)
            .unwrap();
        assert_eq!(snapshot_revision, revision);
        assert_eq!(bytes, [0x12, 0x34, 0x56, 0x78]);

        assert_eq!(
            coordinator.read_guest_memory_with_revision(&process, 0x2000, &mut bytes),
            Err(GuestProcessCoordinatorError::Memory(MemoryError::MissingMapping))
        );
    }

    #[test]
    fn gpu_va_mappings_are_isolated_per_process_and_read_guest_memory() {
        use crate::parallel_runtime_contracts::ResourceAccess;

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let first = coordinator.create_process(address_space()).unwrap();
        let second = coordinator.create_process(address_space()).unwrap();

        coordinator.with_process_mut(&first, |session, _, _| {
            session.address_space_mut().unwrap().write(0x1000, &[0x11, 0x22, 0x33, 0x44]).unwrap();
        }).unwrap();
        coordinator.with_process_mut(&second, |session, _, _| {
            session.address_space_mut().unwrap().write(0x1000, &[0xaa, 0xbb, 0xcc, 0xdd]).unwrap();
        }).unwrap();

        // Every process owns an independent GPU VA space. The same numeric
        // VA and memory handle deliberately resolve to different GuestMemory.
        for token in [&first, &second] {
            coordinator.add_guest_gpu_va_region(token, 0x4000_0000, PAGE_SIZE as u32, 16).unwrap();
            let identity = coordinator.register_guest_gpu_memory(
                token, 7, 0x1000, PAGE_SIZE as u64, ResourceAccess::ReadOnly,
            ).unwrap();
            let gpu_va = coordinator.reserve_guest_gpu_va(
                token, 1, PAGE_SIZE as u32, PAGE_SIZE as u64,
            ).unwrap();
            assert_eq!(gpu_va, 0x4000_0000);
            coordinator.map_guest_gpu_buffer(
                token, identity, 0, PAGE_SIZE as u64, gpu_va,
            ).unwrap();
        }

        let mut first_bytes = [0u8; 4];
        let mut second_bytes = [0u8; 4];
        let first_revision = coordinator.read_guest_gpu_memory_with_revision(
            &first, 0x4000_0000, &mut first_bytes,
        ).unwrap();
        let second_revision = coordinator.read_guest_gpu_memory_with_revision(
            &second, 0x4000_0000, &mut second_bytes,
        ).unwrap();

        assert_eq!(first_bytes, [0x11, 0x22, 0x33, 0x44]);
        assert_eq!(second_bytes, [0xaa, 0xbb, 0xcc, 0xdd]);
        assert!(first_revision > 0);
        assert!(second_revision > 0);
        assert_eq!(
            coordinator.guest_gpu_memory_revision(&first, 0x4000_0000, 4),
            Ok(first_revision)
        );
        assert_eq!(
            coordinator.read_guest_gpu_memory_with_revision(
                &first, 0x4000_2000, &mut first_bytes,
            ),
            Err(GuestProcessCoordinatorError::GpuMemoryMap(
                GuestGpuMemoryMapError::AddressSpace(
                    crate::tegra_gpu_address_space::GpuAddressSpaceError::GpuMappingNotFoundForAddress,
                ),
            ))
        );
    }

    #[test]
    fn process_owned_title_loader_uses_created_address_space_and_state_gate() {
        use crate::cnmt::CnmtSummaryFfi;
        use crate::cnmt_catalog::reconcile_verified_cnmt_with_pfs0;
        use crate::cnmt_title_loader::VerifiedCnmt;
        use crate::package::{pfs0::Pfs0Archive, SliceSource};

        let package_bytes = *b"PFS0\0\0\0\0\0\0\0\0\0\0\0\0";
        let source = SliceSource::new(&package_bytes);
        let package = Pfs0Archive::parse(&source).unwrap();
        let cnmt = VerifiedCnmt::from_parts_for_tests(
            CnmtSummaryFfi {
                content_count: 0,
                trailing_digest_present: 1,
                trailing_digest_verified: 1,
                ..CnmtSummaryFfi::default()
            },
            Vec::new(),
            Vec::new(),
        );
        let catalog = reconcile_verified_cnmt_with_pfs0(&package, &cnmt).unwrap();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let process = coordinator
            .create_process(GuestMemory::new((PAGE_SIZE * 8) as u64).unwrap())
            .unwrap();

        // No program record exists in this synthetic but digest-verified CNMT.
        // The coordinator must call the production loader against its owned
        // GuestMemory and preserve its precise error without creating mappings.
        assert_eq!(
            coordinator.load_authenticated_program_nso_for_process(
                &process,
                &package,
                &cnmt,
                &catalog,
                b"",
                None,
                0,
                0,
                "main.npdm",
                "main",
                0x0600_0000,
            ).err(),
            Some(GuestProcessCoordinatorError::AuthenticatedProgramLoad(
                AuthenticatedProgramNsoLoadError::Program(
                    crate::title_program_loader::ProgramNsoLoadError::ProgramRecordNotFound {
                        id_offset: 0,
                    },
                ),
            ))
        );
        assert_eq!(
            coordinator.with_process_mut(&process, |session, _, _| {
                let memory = session.address_space().unwrap();
                assert_eq!(memory.mapped_bytes(), 0);
                assert_eq!(memory.region_count(), 0);
                assert_eq!(session.state(), GuestProcessState::Created);
                assert_eq!(session.authenticated_program_id(), None);
                assert_eq!(session.thread_count(), 0);
            }),
            Ok(())
        );

        coordinator
            .with_process_mut(&process, |session, _, _| {
                session.begin_loading().unwrap();
            })
            .unwrap();
        assert_eq!(
            coordinator.load_authenticated_program_nso_for_process(
                &process,
                &package,
                &cnmt,
                &catalog,
                b"",
                None,
                0,
                0,
                "main.npdm",
                "main",
                0x0600_0000,
            ).err(),
            Some(GuestProcessCoordinatorError::Process(
                GuestProcessError::InvalidState,
            ))
        );
        assert_eq!(coordinator.process_count(), 1);
    }

    #[test]
    fn authenticated_program_descriptor_initializes_coordinated_main_thread() {
        const NOP: u32 = 0xD503_201F;
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;

        let metadata = authenticated_test_metadata();
        let expected_program_id = metadata.program_id();
        let child_policy = AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &metadata,
            expected_program_id,
        )
        .unwrap();
        // The host fixture pairs an opaque signed test-NPDM capability with
        // a test NSO mapping descriptor; production obtains this value from
        // load_program_nso_with_authenticated_npdm_from_verified_title.
        let mut loaded = LoadedAuthenticatedProgramNso {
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
            additional_modules: Vec::new(),
            npdm: metadata,
        };

        // The same GuestMemory contains the verified loader's executable text
        // mapping and a pre-mapped writable stack region. The coordinator takes
        // ownership only after the loader has finished mapping the NSO.
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut process = coordinator
            .create_process(executable_address_space(&[NOP, SVC_EXIT_PROCESS]))
            .unwrap();

        // Program identity, NSO image extent, executable permission and stack
        // bounds are all checked before NPDM policy is bound or a thread exists.
        assert_eq!(
            coordinator.initialize_loaded_program_main_thread(
                &process,
                &loaded,
                expected_program_id ^ 1,
                0x2000,
                PAGE_SIZE,
            ),
            Err(GuestProcessCoordinatorError::AuthenticatedMainThreadPolicy(
                AuthenticatedGuestThreadPolicyError::ProgramIdMismatch,
            ))
        );
        assert_eq!(
            coordinator.initialize_loaded_program_main_thread(
                &process,
                &loaded,
                expected_program_id,
                0x3000,
                PAGE_SIZE,
            ),
            Err(GuestProcessCoordinatorError::LoadedProgramStackInvalid)
        );
        loaded.module.text_address = 0x3000;
        assert_eq!(
            coordinator.initialize_loaded_program_main_thread(
                &process,
                &loaded,
                expected_program_id,
                0x2000,
                PAGE_SIZE,
            ),
            Err(GuestProcessCoordinatorError::LoadedProgramImageRangeInvalid)
        );
        loaded.module.text_address = 0x1000;
        coordinator
            .with_process_mut(&process, |session, _, _| {
                assert_eq!(session.state(), GuestProcessState::Created);
                assert_eq!(session.authenticated_program_id(), None);
                assert_eq!(session.thread_count(), 0);
            })
            .unwrap();

        let created = coordinator
            .initialize_loaded_program_main_thread(
                &process,
                &loaded,
                expected_program_id,
                0x2000,
                PAGE_SIZE,
            )
            .unwrap();
        assert_eq!(created.thread_id, GUEST_MAIN_THREAD_ID);
        assert_ne!(created.handle, 0);
        assert_eq!(
            coordinator.session_state(&process),
            Ok(GuestProcessState::Ready)
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot {
                processor_slots_in_use: 1,
                thread_local_regions: 1,
                pending_tlr_releases: 0,
            })
        );
        coordinator
            .with_process_mut(&process, |session, scheduler, _| {
                assert_eq!(
                    session.authenticated_program_id(),
                    Some(expected_program_id)
                );
                let main = session.thread(GUEST_MAIN_THREAD_ID).unwrap();
                assert_eq!(main.context.pc, loaded.module.text_address);
                assert_eq!(main.context.sp, 0x3000);
                assert_eq!(main.state, GuestThreadState::Ready);
                assert_eq!(main.priority, i32::from(loaded.npdm.thread_affinity().main_thread_priority()));
                assert_eq!(main.ideal_core_id, i32::from(loaded.npdm.thread_affinity().default_core_id()));
                assert_eq!(main.thread_local_region, Some(created.thread_local_region));
                assert_eq!(main.processor_slot, Some(created.processor_slot));
                assert_eq!(session.resolve_thread_handle(created.handle), Ok(GUEST_MAIN_THREAD_ID));
                assert_eq!(scheduler.pending_thread_count(), 1);
            })
            .unwrap();

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let first = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                child_policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            first.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield
        );
        let exit = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                child_policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            exit.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot::default())
        );
        coordinator.release_process(&mut process).unwrap();
        assert!(!process.is_valid());
        assert_eq!(coordinator.process_count(), 0);
    }

    #[test]
    fn authenticated_main_thread_bootstrap_queues_executes_and_retires_resources() {
        const NOP: u32 = 0xD503_201F;
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;

        let metadata = authenticated_test_metadata();
        assert_eq!(
            AuthenticatedGuestMainThreadPolicy::from_authenticated_npdm(
                &metadata,
                metadata.program_id() ^ 1,
            ),
            Err(AuthenticatedGuestThreadPolicyError::ProgramIdMismatch)
        );
        let child_policy = AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &metadata,
            metadata.program_id(),
        )
        .unwrap();
        let expected_priority = metadata.thread_affinity().main_thread_priority();
        let expected_core = metadata.thread_affinity().default_core_id();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut process = coordinator
            .create_process(executable_address_space(&[NOP, SVC_EXIT_PROCESS]))
            .unwrap();
        coordinator
            .bind_authenticated_program_metadata(&process, &metadata, metadata.program_id())
            .unwrap();
        coordinator
            .with_process_mut(&process, |session, _, _| {
                session.begin_loading().unwrap();
                session.finish_loading().unwrap();
            })
            .unwrap();

        // Invalid loader entry points fail before a processor slot or guest TLR
        // is committed. The same process remains launchable with a valid context.
        let invalid_context = A64State {
            pc: 0x7000,
            sp: 0x3000,
            ..A64State::default()
        };
        assert_eq!(
            coordinator.create_main_thread(&process, 1, invalid_context),
            Err(GuestProcessCoordinatorError::ThreadResources(
                GuestThreadTransactionError::Preflight(
                    crate::guest_thread_create::GuestThreadCreateError::InvalidEntryPoint,
                ),
            ))
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot::default())
        );
        assert_eq!(coordinator.session_state(&process), Ok(GuestProcessState::Ready));

        let initial_context = A64State {
            pc: 0x1000,
            sp: 0x3000,
            x: {
                let mut registers = [0; 31];
                registers[0] = 0x1234_5678;
                registers[18] = 0xAABB_CCDD;
                registers
            },
            ..A64State::default()
        };
        let created = coordinator
            .create_main_thread(&process, 1, initial_context)
            .unwrap();
        assert_eq!(created.thread_id, 1);
        assert_ne!(created.handle, 0);
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot {
                processor_slots_in_use: 1,
                thread_local_regions: 1,
                pending_tlr_releases: 0,
            })
        );
        coordinator
            .with_process_mut(&process, |session, scheduler, _| {
                let thread = session.thread(1).unwrap();
                assert_eq!(thread.state, GuestThreadState::Ready);
                assert_eq!(thread.priority, i32::from(expected_priority));
                assert_eq!(thread.ideal_core_id, i32::from(expected_core));
                assert_eq!(thread.context.pc, 0x1000);
                assert_eq!(thread.context.sp, 0x3000);
                assert_eq!(thread.context.x[0], 0); // Main thread receives null argument.
                assert_eq!(thread.context.x[1], u64::from(created.handle));
                assert_eq!(thread.context.x[18], 0xAABB_CCDD);
                assert_eq!(thread.context.tpidrro_el0, created.thread_local_region);
                assert_eq!(thread.processor_slot, Some(created.processor_slot));
                assert_eq!(thread.thread_local_region, Some(created.thread_local_region));
                assert_eq!(session.resolve_thread_handle(created.handle), Ok(1));
                assert_eq!(scheduler.pending_thread_count(), 1);

                let tls_handle_address = created.thread_local_region
                    + crate::guest_memory::THREAD_LOCAL_REGION_THREAD_HANDLE_OFFSET as u64;
                let mut handle_bytes = [0u8; 4];
                session
                    .address_space()
                    .unwrap()
                    .read(tls_handle_address, &mut handle_bytes)
                    .unwrap();
                assert_eq!(u32::from_le_bytes(handle_bytes), created.handle);
            })
            .unwrap();

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let first_slice = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                child_policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            first_slice.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield
        );
        assert_eq!(
            coordinator.manager_state(&process),
            Ok(GuestProcessManagerState::Running)
        );

        let exit = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                child_policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            exit.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot::default())
        );
        coordinator.release_process(&mut process).unwrap();
        assert!(!process.is_valid());
        assert_eq!(coordinator.process_count(), 0);
    }

    #[test]
    fn coordinator_owns_authenticated_thread_resources_through_create_start_exit() {
        const OUTPUT_HANDLE_POINTER: u64 = 0x8100;
        const CHILD_ENTRY_PC: u64 = 0x1008;
        const CHILD_STACK_TOP: u64 = 0x9000;
        const CREATOR_THREAD_ID: u64 = 1;

        let metadata = authenticated_test_metadata();
        let policy = AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &metadata,
            metadata.program_id(),
        )
        .unwrap();

        let mut coordinator = GuestProcessSessionCoordinator::new();
        let process = coordinator
            .create_process(thread_service_address_space())
            .unwrap();
        coordinator
            .bind_authenticated_program_metadata(&process, &metadata, metadata.program_id())
            .unwrap();
        coordinator
            .with_process_mut(&process, |session, _, _| {
                session.begin_loading().unwrap();
                session.finish_loading().unwrap();
                let mut creator = A64State {
                    pc: 0x1000,
                    sp: CHILD_STACK_TOP,
                    ..A64State::default()
                };
                creator.x[0] = OUTPUT_HANDLE_POINTER;
                creator.x[1] = CHILD_ENTRY_PC;
                creator.x[2] = 0x1122_3344_5566_7788;
                creator.x[3] = CHILD_STACK_TOP;
                creator.x[4] = 20;
                // Native GuestThreadSvcAbi sentinel for the process ideal core.
                creator.x[5] = u64::from((-2i32) as u32);
                session
                    .add_thread(
                        CREATOR_THREAD_ID,
                        creator,
                        GuestThreadState::Ready,
                        20,
                        2,
                    )
                    .unwrap();
            })
            .unwrap();
        assert_eq!(
            coordinator.enqueue_ready_thread(&process, CREATOR_THREAD_ID),
            Ok(EnqueueResult::Queued)
        );

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;

        // Guest SVC #0x08 creates the child, allocates its processor slot/TLR,
        // registers the typed handle and publishes the output pointer last.
        let create = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            create.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ServiceHandled
        );
        let child_handle = coordinator
            .with_process_mut(&process, |session, _, _| {
                let mut bytes = [0u8; 4];
                session
                    .address_space()
                    .unwrap()
                    .read(OUTPUT_HANDLE_POINTER, &mut bytes)
                    .unwrap();
                u32::from_le_bytes(bytes)
            })
            .unwrap();
        assert_ne!(child_handle, 0);
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot {
                processor_slots_in_use: 1,
                thread_local_regions: 1,
                pending_tlr_releases: 0,
            })
        );

        // The guest loads the just-published handle into X0 and executes SVC #9.
        coordinator
            .with_process_mut(&process, |session, _, _| {
                let mut context = session.thread(CREATOR_THREAD_ID).unwrap().context.clone();
                context.pc = 0x1004;
                context.x[0] = u64::from(child_handle);
                session
                    .update_ready_thread_context(CREATOR_THREAD_ID, context)
                    .unwrap();
            })
            .unwrap();
        let start = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            start.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ServiceHandled
        );
        assert_eq!(
            coordinator.with_process_mut(&process, |session, scheduler, _| {
                let child_id = session.resolve_thread_handle(child_handle).unwrap();
                assert_eq!(child_id, 2);
                assert_eq!(session.thread(child_id).unwrap().state, GuestThreadState::Ready);
                assert_eq!(scheduler.pending_thread_count(), 2);
                child_id
            }),
            Ok(2)
        );

        // The child executes its entry NOP, then exits through source-verified
        // SVC #0x0A. Thread-local memory and processor slot are retired once.
        let child_entry = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(child_entry.thread_id, 2);
        assert_eq!(
            child_entry.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield
        );
        let creator_turn = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(creator_turn.thread_id, CREATOR_THREAD_ID);
        let child_exit = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(child_exit.thread_id, 2);
        assert_eq!(
            child_exit.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ThreadExited
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot::default())
        );
        coordinator
            .with_process_mut(&process, |session, _, _| {
                let child_id = session.resolve_thread_handle(child_handle).unwrap();
                let child = session.thread(child_id).unwrap();
                assert_eq!(child.state, GuestThreadState::Exited);
                assert_eq!(child.processor_slot, None);
                assert_eq!(child.thread_local_region, None);
                assert_eq!(
                    session.address_space().unwrap().thread_local_region_count(),
                    0
                );
            })
            .unwrap();

        // An authenticated capability cannot be fabricated for another
        // program ID, and a terminal process must retire the manager before
        // the address space and its resource epoch are released.
        assert!(AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
            &metadata,
            metadata.program_id().wrapping_add(1),
        ).is_err());
        coordinator
            .with_process_mut(&process, |session, _, _| {
                let mut context = session.thread(CREATOR_THREAD_ID).unwrap().context.clone();
                context.pc = 0x1014; // SVC #0x07 ExitProcess
                session
                    .update_ready_thread_context(CREATOR_THREAD_ID, context)
                    .unwrap();
            })
            .unwrap();
        let main_exit = coordinator
            .run_next_slice_with_thread_services(
                &process,
                1,
                &dispatcher,
                policy,
                &mut entropy,
            )
            .unwrap();
        assert_eq!(
            main_exit.disposition,
            crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped
        );
        assert_eq!(
            coordinator.thread_resource_snapshot(&process),
            Ok(GuestThreadResourceSnapshot::default())
        );

        let mut terminal_process = process;
        coordinator.release_process(&mut terminal_process).unwrap();
        assert!(!terminal_process.is_valid());
        assert_eq!(coordinator.process_count(), 0);
    }

    #[test]
    fn coordinated_execution_slices_are_isolated_across_alternating_processes() {
        const NOP: u32 = 0xD503_201F;
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let process_a = coordinator
            .create_process(executable_address_space(&[NOP, NOP, NOP]))
            .unwrap();
        let process_b = coordinator
            .create_process(executable_address_space(&[NOP, NOP, NOP]))
            .unwrap();
        prepare_executable_process(&mut coordinator, &process_a, 1);
        prepare_executable_process(&mut coordinator, &process_b, 1);

        let a_first = coordinator.run_next_slice(&process_a, 1).unwrap();
        assert_eq!(a_first.disposition, crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(a_first.thread_id, 1);
        assert_eq!(coordinator.manager_state(&process_a), Ok(GuestProcessManagerState::Running));

        let b_first = coordinator.run_next_slice(&process_b, 1).unwrap();
        assert_eq!(b_first.disposition, crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(b_first.thread_id, 1);
        assert_eq!(coordinator.manager_state(&process_b), Ok(GuestProcessManagerState::Running));

        let a_second = coordinator.run_next_slice(&process_a, 1).unwrap();
        assert_eq!(a_second.disposition, crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield);

        coordinator
            .with_process_mut(&process_a, |session, scheduler, _| {
                assert_eq!(session.thread(1).unwrap().context.pc, 0x1008);
                assert_eq!(scheduler.pending_thread_count(), 1);
            })
            .unwrap();
        coordinator
            .with_process_mut(&process_b, |session, scheduler, _| {
                assert_eq!(session.thread(1).unwrap().context.pc, 0x1004);
                assert_eq!(scheduler.pending_thread_count(), 1);
            })
            .unwrap();
        assert_eq!(coordinator.process_count(), 2);
    }

    #[test]
    fn coordinated_guest_start_slice_completes_imported_process_wait_once() {
        const NOP: u32 = 0xD503_201F;
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let target = coordinator
            .create_process(executable_address_space(&[NOP, NOP]))
            .unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_executable_process(&mut coordinator, &target, 2);
        prepare_process(&mut coordinator, &waiter, &[1]);

        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();
        block_on_process(&mut coordinator, &waiter, imported);

        let step = coordinator.run_next_slice(&target, 1).unwrap();
        assert_eq!(step.disposition, crate::guest_scheduler::GuestSchedulerDisposition::SliceBudgetYield);
        assert_eq!(coordinator.manager_state(&target), Ok(GuestProcessManagerState::Running));

        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.pending_wait_count(), 0);
                let completion = runtime.peek_completion().unwrap();
                assert_eq!(completion.result, GuestSyncSvcResult::Success);
                assert_eq!(completion.index, 0);
                assert_eq!(runtime.is_signaled(session, imported), Ok(true));
                assert_eq!(runtime.reset_signal(session, imported), GuestSyncSvcResult::Success);
            })
            .unwrap();

        // Returning to another coordinated turn must not republish the start
        // edge after ResetSignal has cleared it.
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.is_signaled(session, imported), Ok(false));
            })
            .unwrap();
    }

    #[test]
    fn coordinated_exit_process_svc_notifies_waiter_and_allows_target_release() {
        // SVC #0x07 is the source-verified ExitProcess entry.
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut target = coordinator
            .create_process(executable_address_space(&[SVC_EXIT_PROCESS]))
            .unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_executable_process(&mut coordinator, &target, 2);
        prepare_process(&mut coordinator, &waiter, &[1]);

        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();
        block_on_process(&mut coordinator, &waiter, imported);

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let step = coordinator
            .run_next_slice_with_services(&target, 1, &dispatcher)
            .unwrap();
        assert_eq!(step.disposition, crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped);
        assert_eq!(coordinator.session_state(&target), Ok(GuestProcessState::Stopped));
        assert_eq!(coordinator.manager_state(&target), Ok(GuestProcessManagerState::Exited));

        coordinator.release_process(&mut target).unwrap();
        assert!(!target.is_valid());
        assert_eq!(coordinator.process_count(), 1);
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.pending_wait_count(), 0);
                let completion = runtime.peek_completion().unwrap();
                assert_eq!(completion.result, GuestSyncSvcResult::Success);
                assert_eq!(completion.index, 0);
                assert_eq!(runtime.is_signaled(session, imported), Ok(true));
            })
            .unwrap();
    }

    #[test]
    fn process_start_fans_out_once_and_reset_signal_stays_cleared() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let target = coordinator.create_process(address_space()).unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_process(&mut coordinator, &target, &[2]);
        prepare_process(&mut coordinator, &waiter, &[1]);

        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();
        block_on_process(&mut coordinator, &waiter, imported);

        coordinator
            .with_process_mut(&target, |session, _, _| {
                session.start_thread(2).unwrap();
            })
            .unwrap();
        assert_eq!(
            coordinator.manager_state(&target),
            Ok(GuestProcessManagerState::Running)
        );
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.pending_wait_count(), 0);
                let completion = runtime.peek_completion().unwrap();
                assert_eq!(completion.result, GuestSyncSvcResult::Success);
                assert_eq!(completion.index, 0);
                assert_eq!(runtime.is_signaled(session, imported), Ok(true));
                assert_eq!(
                    runtime.reset_signal(session, imported),
                    GuestSyncSvcResult::Success
                );
            })
            .unwrap();

        // A later coordinator turn must not replay a published start signal
        // after the guest explicitly reset it.
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.is_signaled(session, imported), Ok(false));
            })
            .unwrap();
    }

    #[test]
    fn terminal_state_completes_wait_and_remains_signaled_after_target_release() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut target = coordinator.create_process(address_space()).unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_process(&mut coordinator, &target, &[]);
        prepare_process(&mut coordinator, &waiter, &[1]);

        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();
        block_on_process(&mut coordinator, &waiter, imported);

        coordinator
            .with_process_mut(&target, |session, _, _| {
                session.request_stop().unwrap();
            })
            .unwrap();
        assert_eq!(
            coordinator.session_state(&target),
            Ok(GuestProcessState::Stopped)
        );
        assert_eq!(
            coordinator.manager_state(&target),
            Ok(GuestProcessManagerState::Exited)
        );

        coordinator.release_process(&mut target).unwrap();
        assert!(!target.is_valid());
        assert_eq!(coordinator.process_count(), 1);

        // Imported process objects are local snapshots; dropping the target
        // session cannot unset the terminal signal or invalidate the handle.
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.is_signaled(session, imported), Ok(true));
                let completion = runtime.peek_completion().unwrap();
                assert_eq!(completion.result, GuestSyncSvcResult::Success);
                assert_eq!(completion.index, 0);
            })
            .unwrap();
    }

    #[test]
    fn self_and_foreign_process_imports_are_rejected() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let first = coordinator.create_process(address_space()).unwrap();
        assert_eq!(
            coordinator.import_process_wait_handle(&first, &first),
            Err(GuestProcessCoordinatorError::SelfProcessWaitUnsupported)
        );

        let mut other_coordinator = GuestProcessSessionCoordinator::new();
        let foreign = other_coordinator.create_process(address_space()).unwrap();
        assert_eq!(
            coordinator.import_process_wait_handle(&first, &foreign),
            Err(GuestProcessCoordinatorError::InvalidToken)
        );
    }

    #[test]
    fn process_created_after_target_started_imports_initial_state_without_replay() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let target = coordinator.create_process(address_space()).unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_process(&mut coordinator, &target, &[2]);
        prepare_process(&mut coordinator, &waiter, &[1]);

        coordinator
            .with_process_mut(&target, |session, _, _| {
                session.start_thread(2).unwrap();
            })
            .unwrap();
        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();

        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.is_signaled(session, imported), Ok(true));
                assert_eq!(
                    runtime.reset_signal(session, imported),
                    GuestSyncSvcResult::Success
                );
            })
            .unwrap();
        coordinator
            .with_process_mut(&waiter, |session, _, runtime| {
                assert_eq!(runtime.is_signaled(session, imported), Ok(false));
            })
            .unwrap();
    }

    #[test]
    fn terminal_target_release_occurs_after_waiter_notification() {
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut target = coordinator.create_process(address_space()).unwrap();
        let waiter = coordinator.create_process(address_space()).unwrap();
        prepare_process(&mut coordinator, &target, &[]);
        prepare_process(&mut coordinator, &waiter, &[1]);
        let imported = coordinator
            .import_process_wait_handle(&waiter, &target)
            .unwrap();
        block_on_process(&mut coordinator, &waiter, imported);

        coordinator
            .with_process_mut(&target, |session, _, _| {
                session.request_stop().unwrap();
            })
            .unwrap();

        coordinator.release_process(&mut target).unwrap();
        assert_eq!(coordinator.process_count(), 1);
    }

    #[test]
    fn authenticated_nso_bootstrap_maps_stack_atomically_into_process_memory() {
        const NOP: u32 = 0xD503_201F;
        const SVC_EXIT_PROCESS: u32 = 0xD400_00E1;
        let metadata = authenticated_test_metadata();
        let expected_program_id = metadata.program_id();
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
            additional_modules: Vec::new(),
            npdm: metadata,
        };
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let mut process = coordinator
            .create_process(executable_address_space(&[NOP, SVC_EXIT_PROCESS]))
            .unwrap();

        // Failed authentication must not leave a stack mapping in the process.
        assert!(matches!(
            coordinator.initialize_loaded_program_main_thread_with_owned_stack(
                &process, &loaded, expected_program_id ^ 1, 0x3000, PAGE_SIZE,
            ),
            Err(GuestProcessCoordinatorError::AuthenticatedMainThreadPolicy(
                AuthenticatedGuestThreadPolicyError::ProgramIdMismatch
            ))
        ));
        coordinator.with_process_mut(&process, |session, _, _| {
            let memory = session.address_space().unwrap();
            assert!(!memory.validate_write(0x3000, PAGE_SIZE));
            assert_eq!(session.thread_count(), 0);
            assert_eq!(session.state(), GuestProcessState::Created);
        }).unwrap();

        let created = coordinator.initialize_loaded_program_main_thread_with_owned_stack(
            &process, &loaded, expected_program_id, 0x3000, PAGE_SIZE,
        ).unwrap();
        assert_ne!(created.handle, 0);
        coordinator.with_process_mut(&process, |session, scheduler, _| {
            assert!(session.address_space().unwrap().validate_write(0x3000, PAGE_SIZE));
            assert_eq!(session.thread(GUEST_MAIN_THREAD_ID).unwrap().context.sp, 0x4000);
            assert_eq!(session.state(), GuestProcessState::Ready);
            assert_eq!(scheduler.pending_thread_count(), 1);
        }).unwrap();

        let mut dispatcher = GuestSvcDispatcher::new();
        assert!(register_core_guest_svc_handlers(&mut dispatcher));
        let mut entropy = TestThreadEntropy;
        let exit = coordinator.run_next_slice_with_thread_services(
            &process, 2, &dispatcher,
            AuthenticatedGuestThreadCreatePolicy::from_authenticated_npdm(
                &loaded.npdm, expected_program_id,
            ).unwrap(),
            &mut entropy,
        ).unwrap();
        assert_eq!(exit.disposition, crate::guest_scheduler::GuestSchedulerDisposition::ProcessStopped);
        assert_eq!(coordinator.thread_resource_snapshot(&process), Ok(GuestThreadResourceSnapshot::default()));
        coordinator.release_process(&mut process).unwrap();
    }

    #[test]
    fn managed_process_runtime_is_charged_to_system_core_until_teardown() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        };

        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let runtime_bytes = core::mem::size_of::<ManagedGuestProcess>() as u64;
        assert!(runtime_bytes > 0);
        assert!(runtime_bytes < plan.system_core_bytes);

        let memory = GuestMemory::new_with_pools(
            (PAGE_SIZE * 4) as u64,
            pools.clone(),
        ).unwrap();
        let mut coordinator = GuestProcessSessionCoordinator::new();
        let _token = coordinator.create_process(memory).unwrap();
        assert_eq!(pools.snapshot().system_core_used_bytes, runtime_bytes);

        drop(coordinator);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn process_creation_fails_cleanly_when_system_core_cannot_reserve_runtime_metadata() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, SYSTEM_CORE_DISCIPLINE_BYTES,
        };

        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let runtime_bytes = core::mem::size_of::<ManagedGuestProcess>() as u64;
        let filler_bytes = SYSTEM_CORE_DISCIPLINE_BYTES - runtime_bytes + 1;
        let filler = pools.reserve_system_core(filler_bytes).unwrap();

        let memory = GuestMemory::new_with_pools(
            (PAGE_SIZE * 4) as u64,
            pools.clone(),
        ).unwrap();
        let mut coordinator = GuestProcessSessionCoordinator::new();
        assert!(matches!(
            coordinator.create_process(memory),
            Err(GuestProcessCoordinatorError::OutOfResource),
        ));
        assert_eq!(pools.snapshot().system_core_used_bytes, filler_bytes);

        drop(filler);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn coordinator_reports_a_stable_abi_surface() {
        assert!(GuestProcessSessionCoordinator::abi_self_check());
    }
}
